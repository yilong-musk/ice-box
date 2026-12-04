// SPDX-License-Identifier: GPL-3.0-or-later

//! Deny-by-default sanitizer for sing-box JSON loaded by an elevated core.
//!
//! The unprivileged app (and a remote subscription) can write `config.json`, so
//! this crate is the privileged-side filter: unknown inbound keys, disallowed
//! outbound / DNS server types, remote `route.rule_set` URLs, and
//! filesystem-referencing keys are rejected with a JSON pointer.
//!
//! Local rule-set files are content-checked too: `ice-rule-set` decodes and
//! re-encodes each one, so the elevated core only parses JSON this side wrote.

use std::fs;
use std::path::{Path, PathBuf};

use ice_types::{
    is_loopback_host, is_plausible_clash_api_secret, is_restricted_fetch_host,
    EXAMPLE_CLASH_API_SECRET,
};
use serde_json::{json, Map, Value};

/// Upper bound on a sanitised config after parse (8 MiB).
pub const MAX_CONFIG_BYTES: usize = 8 * 1024 * 1024;
/// Upper bound on a single local `rule_set` file read for staging. Sized for
/// canonical source JSON (a large GeoIP country is several MiB); the output
/// is bounded again by `ice_rule_set::Limits`.
pub const MAX_RULE_SET_BYTES: usize = 32 * 1024 * 1024;
/// Upper bound on `outbounds` array length.
pub const MAX_OUTBOUNDS: usize = 640;
/// Upper bound on `route.rules` array length.
pub const MAX_ROUTE_RULES: usize = 10_000;

/// Paths and policy the privileged caller already owns.
#[derive(Debug, Clone)]
pub struct GuardContext {
    /// App data dir. `route.rule_set[].path` may canonicalise here (GeoIP
    /// copies live under `data_dir/geoip`) or under [`Self::resources_dir`].
    pub data_dir: PathBuf,
    /// Bundled resources directory.
    pub resources_dir: PathBuf,
    /// When set, `log` is replaced so `output` is this helper-owned file.
    pub log_output: Option<PathBuf>,
    /// When set, any `experimental.cache_file.path` is overwritten to this
    /// helper-owned file. The object is not created if it was absent (the
    /// generator keeps cache_file off so a cached Clash mode cannot override
    /// `default_mode`).
    pub cache_file_path: Option<PathBuf>,
    /// Root/admin-owned directory. Local `rule_set` files are copied here so
    /// sing-box never opens a user-writable path after sanitise. Required
    /// when the config contains local rule-sets.
    pub rule_set_staging_dir: Option<PathBuf>,
}

/// Rejection with a JSON pointer locating the first offending field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardError {
    pub pointer: String,
    pub message: String,
}

impl GuardError {
    pub fn new(pointer: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            pointer: pointer.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for GuardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.pointer.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.pointer, self.message)
        }
    }
}

impl std::error::Error for GuardError {}

const ALLOWED_OUTBOUND_TYPES: &[&str] = &[
    "direct",
    "block",
    "dns",
    "selector",
    "urltest",
    "fallback",
    "loadbalance",
    "shadowsocks",
    "vmess",
    "vless",
    "trojan",
    "hysteria",
    "hysteria2",
    "tuic",
    "http",
    "socks",
    "anytls",
    "wireguard",
    "shadowtls",
];

/// DNS servers the generator and Clash parser actually emit. `hosts` is
/// excluded: its `path` is a filesystem hosts file, not a DoH URL path.
const ALLOWED_DNS_SERVER_TYPES: &[&str] = &[
    "local", "tls", "https", "h3", "tcp", "udp", "quic", "fakeip", "rcode",
];

const MIXED_INBOUND_KEYS: &[&str] = &["type", "tag", "listen", "listen_port"];
const TUN_INBOUND_KEYS: &[&str] = &[
    "type",
    "tag",
    "interface_name",
    "address",
    "mtu",
    "auto_route",
    "strict_route",
    "dns_mode",
    "stack",
    "route_exclude_address",
    "loopback_address",
    "exclude_package",
];

/// Whether `ty` is allowed as an elevated (or subscription) outbound type.
pub fn outbound_type_is_allowed(ty: &str) -> bool {
    ALLOWED_OUTBOUND_TYPES.contains(&ty)
}

/// Whether `ty` is allowed as a DNS server in generated / elevated configs.
pub fn dns_server_type_is_allowed(ty: &str) -> bool {
    ALLOWED_DNS_SERVER_TYPES.contains(&ty)
}

/// Keep only `type: local` rule-sets that have a path and no remote URL.
/// Used by the config builder so the user-mode core never fetches `remote`
/// rule-sets; the elevated sanitizer still fail-closes if any slip through.
pub fn retain_local_rule_sets(sets: &mut Vec<Value>) {
    sets.retain(rule_set_is_local_only);
}

/// Drop DNS servers whose type is not on the elevated allowlist (notably
/// `hosts`, whose `path` is a filesystem file).
pub fn retain_allowed_dns_servers(dns: &mut Value) {
    let Some(servers) = dns.get_mut("servers").and_then(|v| v.as_array_mut()) else {
        return;
    };
    servers.retain(|server| {
        server
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(dns_server_type_is_allowed)
    });
}

/// Whether a DNS configuration uses rule fields that sing-box 1.14 only
/// accepts in legacy DNS mode.
///
/// Legacy address filters (`ip_cidr`, `ip_is_private`, `ip_accept_any`)
/// without `match_response`, the legacy `strategy` rule action option, and
/// `rule_set_ip_cidr_accept_empty` all put the DNS router in legacy mode.
/// Rule-set references are reported separately by
/// [`dns_rules_reference_rule_set_without_match_response`]: a domain-only set
/// is valid next to `evaluate`, while a GeoIP (`ip_cidr`-only) set is not.
pub fn dns_rules_use_legacy_fields(dns: &Value) -> bool {
    let mut legacy = false;
    visit_dns_rules(dns, &mut |rule| {
        if !match_response_enabled(rule) {
            let address_filter = rule.get("ip_cidr").is_some()
                || rule.get("ip_is_private").and_then(Value::as_bool) == Some(true)
                || rule.get("ip_accept_any").and_then(Value::as_bool) == Some(true);
            if address_filter {
                legacy = true;
            }
        }
        if rule.get("rule_set_ip_cidr_accept_empty").is_some() || rule.get("strategy").is_some() {
            legacy = true;
        }
    });
    legacy
}

/// Whether a DNS rule without `match_response` references a rule-set that is
/// known to contain `ip_cidr` entries.
///
/// sing-box 1.14 rejects such a rule when the referenced set contains only
/// `ip_cidr` entries and the DNS block also uses `query_type` / `ip_version`.
/// `is_legacy_rule_set` supplies the caller's knowledge of the sets: generated
/// GeoIP sets are `ip_cidr`-only, while domain-only GeoSite sets are valid in
/// modern DNS mode. Unknown or domain-only sets must not force legacy mode.
pub fn dns_rules_reference_rule_set_without_match_response(
    dns: &Value,
    is_legacy_rule_set: impl Fn(&str) -> bool,
) -> bool {
    let mut references = false;
    visit_dns_rules(dns, &mut |rule| {
        if match_response_enabled(rule) {
            return;
        }
        match rule.get("rule_set") {
            Some(Value::String(tag)) => {
                if is_legacy_rule_set(tag) {
                    references = true;
                }
            }
            Some(Value::Array(tags)) => {
                if tags
                    .iter()
                    .filter_map(Value::as_str)
                    .any(&is_legacy_rule_set)
                {
                    references = true;
                }
            }
            _ => {}
        }
    });
    references
}

/// Whether a DNS configuration uses a 1.14 feature that disables legacy DNS
/// mode. These cannot be combined with the legacy fields detected by
/// [`dns_rules_use_legacy_fields`].
///
/// Mirrors the upstream `defaultRuleDisablesLegacyDNSMode` /
/// `dnsRuleActionDisablesLegacyDNSMode` checks, except `query_type` /
/// `ip_version`: callers strip those separately because legacy profiles can
/// tolerate losing the address-family narrowing.
pub fn dns_rules_use_features_that_disable_legacy_mode(dns: &Value) -> bool {
    let mut disables_legacy = false;
    visit_dns_rules(dns, &mut |rule| {
        if match_response_enabled(rule)
            || matches!(
                rule.get("action").and_then(Value::as_str),
                Some("evaluate" | "respond")
            )
            || rule.get("response_rcode").is_some()
            || rule.get("response_answer").is_some()
            || rule.get("response_ns").is_some()
            || rule.get("response_extra").is_some()
            || json_is_trueish(rule.get("race"))
            || json_is_trueish(rule.get("speculative"))
            || json_is_trueish(rule.get("disable_optimistic_cache"))
        {
            disables_legacy = true;
        }
    });
    disables_legacy
}

/// Remove `query_type` and `ip_version` from DNS rules, including logical
/// sub-rules. Returns the number of fields removed.
///
/// Used when a profile is kept in legacy DNS mode: keeping the address-family
/// fields would make sing-box 1.14 reject the whole DNS configuration at
/// startup. A rule left with no match condition is dropped instead of leaving
/// the action behind: an action-only DNS rule matches every query, which would
/// silently change routing (for example sending all queries to the `local`
/// server instead of only AAAA).
pub fn strip_dns_rule_address_family_fields(dns: &mut Value) -> usize {
    let mut removed = 0;
    let Some(rules) = dns.get_mut("rules").and_then(Value::as_array_mut) else {
        return removed;
    };
    let mut index = 0;
    while index < rules.len() {
        let (count, drop_rule) = strip_address_family_fields(&mut rules[index]);
        removed += count;
        if drop_rule {
            rules.remove(index);
        } else {
            index += 1;
        }
    }
    removed
}

/// Returns `(removed fields, drop rule)`. A rule that only carried
/// `query_type` / `ip_version` has no matching condition left: keeping its
/// action fields would turn it into an unconditional rule, so drop it.
fn strip_address_family_fields(rule: &mut Value) -> (usize, bool) {
    let Some(obj) = rule.as_object_mut() else {
        return (0, false);
    };
    let mut removed = 0;
    if obj.remove("query_type").is_some() {
        removed += 1;
    }
    if obj.remove("ip_version").is_some() {
        removed += 1;
    }
    if let Some(sub_rules) = obj.get_mut("rules").and_then(Value::as_array_mut) {
        let mut index = 0;
        while index < sub_rules.len() {
            let (count, drop_rule) = strip_address_family_fields(&mut sub_rules[index]);
            removed += count;
            if drop_rule {
                sub_rules.remove(index);
            } else {
                index += 1;
            }
        }
    }
    let has_children = obj
        .get("rules")
        .and_then(Value::as_array)
        .is_some_and(|rules| !rules.is_empty());
    // Only drop an action-only rule when stripping actually removed one of its
    // match conditions. A pre-existing unconditional rule is left untouched:
    // it did not become match-all because of this rewrite. An empty logical
    // wrapper is still removed as before.
    let structurally_empty = !has_children
        && obj
            .keys()
            .all(|key| matches!(key.as_str(), "type" | "mode" | "rules" | "invert"));
    let no_match_condition = !has_children
        && obj
            .keys()
            .all(|key| is_dns_rule_non_match_key(key.as_str()));
    (
        removed,
        structurally_empty || (removed > 0 && no_match_condition),
    )
}

/// DNS rule keys that configure an action or the logical wrapper instead of
/// narrowing which queries match. Unknown keys count as match conditions, so
/// an unrecognised matcher keeps the rule.
fn is_dns_rule_non_match_key(key: &str) -> bool {
    matches!(
        key,
        "type"
            | "mode"
            | "rules"
            | "invert"
            | "match_response"
            | "action"
            | "server"
            | "tag"
            | "strategy"
            | "disable_cache"
            | "disable_optimistic_cache"
            | "timeout"
            | "rewrite_ttl"
            | "client_subnet"
            | "remove_client_subnet"
            | "speculative"
            | "race"
            | "method"
            | "no_drop"
            | "rcode"
            | "answer"
            | "ns"
            | "extra"
            | "rule_set_ip_cidr_accept_empty"
            | "rule_set_ip_cidr_match_source"
            | "rule_set_ipcidr_match_source"
    )
}

/// `match_response` accepts a boolean or a non-empty response tag.
fn match_response_enabled(rule: &Map<String, Value>) -> bool {
    match rule.get("match_response") {
        Some(Value::Bool(enabled)) => *enabled,
        Some(Value::String(tag)) => !tag.is_empty(),
        _ => false,
    }
}

/// Visit every top-level and nested logical DNS rule.
fn visit_dns_rules(dns: &Value, visit: &mut impl FnMut(&Map<String, Value>)) {
    let Some(rules) = dns.get("rules").and_then(Value::as_array) else {
        return;
    };
    for rule in rules {
        visit_dns_rule(rule, visit);
    }
}

fn visit_dns_rule(rule: &Value, visit: &mut impl FnMut(&Map<String, Value>)) {
    let Some(obj) = rule.as_object() else {
        return;
    };
    visit(obj);
    if let Some(sub_rules) = obj.get("rules").and_then(Value::as_array) {
        for sub_rule in sub_rules {
            visit_dns_rule(sub_rule, visit);
        }
    }
}

fn rule_set_is_local_only(set: &Value) -> bool {
    let Some(obj) = set.as_object() else {
        return false;
    };
    if obj.get("type").and_then(Value::as_str) != Some("local") {
        return false;
    }
    if obj.contains_key("url") || obj.contains_key("download_url") {
        return false;
    }
    obj.get("path")
        .and_then(Value::as_str)
        .is_some_and(|path| !path.is_empty())
}

/// Read a user-supplied config without following a final-component symlink
/// or buffering more than [`MAX_CONFIG_BYTES`]. FIFOs / pipes are opened
/// non-blocking so a planted pipe cannot stall a privileged reader.
pub fn read_config_file(path: &Path) -> Result<Vec<u8>, GuardError> {
    let (_canon, raw) = open_unfollowed_regular(path, MAX_CONFIG_BYTES)
        .map_err(|err| GuardError::new("", format!("open config {}: {err}", path.display())))?;
    Ok(raw)
}

/// Read a local rule-set file without following a final-component symlink,
/// capped at [`MAX_RULE_SET_BYTES`].
pub fn read_rule_set_file(path: &Path) -> Result<Vec<u8>, GuardError> {
    let (_canon, raw) = open_unfollowed_regular(path, MAX_RULE_SET_BYTES)
        .map_err(|err| GuardError::new("", format!("open rule_set {}: {err}", path.display())))?;
    Ok(raw)
}

/// Read a user-supplied config and verify its opened file descriptor resolves
/// strictly inside `allowed_root` (closes intermediate-directory symlink TOCTOU).
pub fn read_config_file_within(path: &Path, allowed_root: &Path) -> Result<Vec<u8>, GuardError> {
    let root_canon = allowed_root.canonicalize().map_err(|err| {
        GuardError::new(
            "",
            format!("canonicalize root {}: {err}", allowed_root.display()),
        )
    })?;
    let (canon, raw) = open_unfollowed_regular(path, MAX_CONFIG_BYTES)
        .map_err(|err| GuardError::new("", format!("open config {}: {err}", path.display())))?;
    let within = canon.starts_with(&root_canon)
        && canon
            .strip_prefix(&root_canon)
            .is_ok_and(|rest| !rest.as_os_str().is_empty());
    if !within {
        return Err(GuardError::new(
            "",
            format!(
                "config path {} resolves outside allowed root",
                path.display()
            ),
        ));
    }
    Ok(raw)
}

/// Hosts allowed as `urltest` / `fallback` health-check targets. A hostname
/// denylist is not enough: sing-box resolves again (DNS rebinding) and
/// abbreviated/decimal IPs bypass `IpAddr` parsing. Pin to well-known
/// connectivity-check names that ice-box itself uses (`DELAY_TEST_URL`).
const HEALTH_CHECK_HOSTS: &[&str] = &[
    "www.gstatic.com",
    "gstatic.com",
    "connectivitycheck.gstatic.com",
    "www.google.com",
    "cp.cloudflare.com",
];

/// Probe URL used by `urltest` (and Clash `url-test` / `fallback`) groups.
/// HTTP(S) to an allowlisted public connectivity-check host only.
pub fn health_check_url_is_allowed(raw: &str) -> bool {
    let Some((host, path)) = parse_http_url_parts(raw) else {
        return false;
    };
    if is_restricted_fetch_host(&host) {
        return false;
    }
    HEALTH_CHECK_HOSTS.contains(&host.as_str()) && matches!(path.as_str(), "/" | "/generate_204")
}

/// Check a single outbound object (subscription normalisation). Does not
/// require a [`GuardContext`].
pub fn check_outbound(value: &Value) -> Result<(), GuardError> {
    let obj = value
        .as_object()
        .ok_or_else(|| GuardError::new("", "outbound must be a JSON object"))?;
    let ty = obj
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| GuardError::new("/type", "outbound is missing type"))?;
    if !outbound_type_is_allowed(ty) {
        return Err(GuardError::new(
            "/type",
            format!("outbound type {ty:?} is not allowed"),
        ));
    }
    reject_non_canonical_keys(value, "")?;
    reject_wireguard_system(obj, "")?;
    if ty == "urltest" || ty == "fallback" {
        validate_health_check_url(obj, "")?;
    }
    walk_forbidden(value, "", None)?;
    Ok(())
}

/// Validate and, when the context supplies helper-owned paths, overwrite
/// `log` / `cache_file.path`. On success `cfg` is safe to write to a
/// privileged path and pass to sing-box.
pub fn sanitize_for_elevated_core(cfg: &mut Value, ctx: &GuardContext) -> Result<(), GuardError> {
    let encoded_len = serde_json::to_vec(cfg)
        .map_err(|err| GuardError::new("", format!("serialize config: {err}")))?
        .len();
    if encoded_len > MAX_CONFIG_BYTES {
        return Err(GuardError::new(
            "",
            format!("config exceeds {MAX_CONFIG_BYTES} bytes"),
        ));
    }
    if !cfg.is_object() {
        return Err(GuardError::new("", "config root must be a JSON object"));
    }

    let outbound_len = cfg
        .get("outbounds")
        .and_then(|v| v.as_array())
        .ok_or_else(|| GuardError::new("/outbounds", "outbounds must be an array"))?
        .len();
    let endpoint_len = cfg
        .get("endpoints")
        .and_then(|v| v.as_array())
        .map(|endpoints| endpoints.len())
        .unwrap_or(0);
    if outbound_len + endpoint_len > MAX_OUTBOUNDS {
        return Err(GuardError::new(
            "/outbounds",
            format!(
                "outbound count {} exceeds {MAX_OUTBOUNDS}",
                outbound_len + endpoint_len
            ),
        ));
    }
    if outbound_len == 0 {
        return Err(GuardError::new("/outbounds", "outbounds must not be empty"));
    }

    reject_ungated_top_level(cfg)?;
    validate_inbounds(cfg)?;

    if let Some(rule_len) = cfg
        .get("route")
        .and_then(|r| r.get("rules"))
        .and_then(|v| v.as_array())
        .map(|a| a.len())
    {
        if rule_len > MAX_ROUTE_RULES {
            return Err(GuardError::new(
                "/route/rules",
                format!("rule count {rule_len} exceeds {MAX_ROUTE_RULES}"),
            ));
        }
    }

    validate_outbounds(cfg)?;
    validate_dns_servers(cfg)?;
    // Go's encoding/json matches struct fields with Unicode EqualFold; require
    // lowercase snake_case keys everywhere except HTTP header maps.
    reject_non_canonical_keys(cfg, "")?;
    validate_experimental(cfg)?;
    validate_clash_controller(cfg)?;
    walk_forbidden(cfg, "", Some(ctx))?;
    validate_rule_set_paths(cfg, ctx)?;
    apply_helper_overrides(cfg, ctx);
    Ok(())
}

/// A mixed-inbound config the sanitizer accepts. Used by helper tests.
pub fn minimal_allowed_config() -> Value {
    json!({
        "log": { "level": "info", "timestamp": true },
        "inbounds": [{
            "type": "mixed",
            "tag": "mixed-in",
            "listen": "127.0.0.1",
            "listen_port": 17890
        }],
        "outbounds": [{ "type": "direct", "tag": "direct" }],
        "route": { "final": "direct" },
        "experimental": {
            "clash_api": {
                "external_controller": "127.0.0.1:19090",
                "secret": EXAMPLE_CLASH_API_SECRET
            }
        }
    })
}

const ALLOWED_TOP_LEVEL_KEYS: &[&str] = &[
    "log",
    "dns",
    "inbounds",
    "outbounds",
    "endpoints",
    "route",
    "experimental",
];

fn reject_ungated_top_level(cfg: &Value) -> Result<(), GuardError> {
    if let Some(obj) = cfg.as_object() {
        for key in obj.keys() {
            if !ALLOWED_TOP_LEVEL_KEYS.contains(&key.as_str()) {
                return Err(GuardError::new(
                    format!("/{}", json_pointer_escape(key)),
                    format!("{key} is not allowed in an elevated config"),
                ));
            }
        }
    }
    validate_endpoints(cfg)
}

const WIREGUARD_ENDPOINT_KEYS: &[&str] = &[
    "type",
    "tag",
    "address",
    "private_key",
    "listen_port",
    "peers",
    "mtu",
    "udp_timeout",
    "workers",
    "detour",
];

const WIREGUARD_PEER_KEYS: &[&str] = &[
    "address",
    "port",
    "public_key",
    "pre_shared_key",
    "allowed_ips",
    "persistent_keepalive_interval",
    "reserved",
];

/// Client WireGuard endpoints are the sing-box 1.13 replacement for the
/// removed outbound. `system`, interface names, and filesystem keys stay
/// rejected. `services` stays rejected entirely.
fn validate_endpoints(cfg: &Value) -> Result<(), GuardError> {
    let Some(endpoints) = cfg.get("endpoints") else {
        return Ok(());
    };
    let endpoints = endpoints
        .as_array()
        .ok_or_else(|| GuardError::new("/endpoints", "endpoints must be an array"))?;
    for (idx, endpoint) in endpoints.iter().enumerate() {
        let pointer = format!("/endpoints/{idx}");
        let obj = endpoint
            .as_object()
            .ok_or_else(|| GuardError::new(&pointer, "endpoint must be a JSON object"))?;
        let ty = obj.get("type").and_then(Value::as_str).ok_or_else(|| {
            GuardError::new(format!("{pointer}/type"), "endpoint is missing type")
        })?;
        if ty != "wireguard" {
            return Err(GuardError::new(
                format!("{pointer}/type"),
                format!("endpoint type {ty:?} is not allowed"),
            ));
        }
        reject_wireguard_system(obj, &pointer)?;
        for key in obj.keys() {
            if !WIREGUARD_ENDPOINT_KEYS.contains(&key.as_str()) {
                return Err(GuardError::new(
                    format!("{pointer}/{}", json_pointer_escape(key)),
                    format!("endpoint key {key:?} is not allowed"),
                ));
            }
        }
        if let Some(port_val) = obj.get("listen_port") {
            let Some(port) = port_val.as_u64() else {
                return Err(GuardError::new(
                    format!("{pointer}/listen_port"),
                    "wireguard endpoint listen_port must be an integer",
                ));
            };
            if port != 0 && !(1024..=65535).contains(&port) {
                return Err(GuardError::new(
                    format!("{pointer}/listen_port"),
                    format!("wireguard endpoint listen_port {port} must be 0 or in 1024..=65535"),
                ));
            }
        }
        let private_key = obj.get("private_key").and_then(Value::as_str).unwrap_or("");
        if private_key.is_empty() {
            return Err(GuardError::new(
                format!("{pointer}/private_key"),
                "wireguard endpoint requires private_key",
            ));
        }
        let peers = obj.get("peers").and_then(Value::as_array).ok_or_else(|| {
            GuardError::new(
                format!("{pointer}/peers"),
                "wireguard endpoint requires peers",
            )
        })?;
        if peers.is_empty() {
            return Err(GuardError::new(
                format!("{pointer}/peers"),
                "wireguard endpoint requires peers",
            ));
        }
        for (peer_idx, peer) in peers.iter().enumerate() {
            let peer_pointer = format!("{pointer}/peers/{peer_idx}");
            let peer_obj = peer.as_object().ok_or_else(|| {
                GuardError::new(&peer_pointer, "wireguard peer must be a JSON object")
            })?;
            for key in peer_obj.keys() {
                if !WIREGUARD_PEER_KEYS.contains(&key.as_str()) {
                    return Err(GuardError::new(
                        format!("{peer_pointer}/{}", json_pointer_escape(key)),
                        format!("wireguard peer key {key:?} is not allowed"),
                    ));
                }
            }
            if peer_obj
                .get("public_key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
            {
                return Err(GuardError::new(
                    format!("{peer_pointer}/public_key"),
                    "wireguard peer requires public_key",
                ));
            }
            if peer_obj
                .get("address")
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
            {
                return Err(GuardError::new(
                    format!("{peer_pointer}/address"),
                    "wireguard peer requires address",
                ));
            }
        }
    }
    Ok(())
}

fn validate_inbounds(cfg: &Value) -> Result<(), GuardError> {
    let inbounds = cfg
        .get("inbounds")
        .and_then(|v| v.as_array())
        .ok_or_else(|| GuardError::new("/inbounds", "inbounds must be an array"))?;
    if inbounds.is_empty() {
        return Err(GuardError::new("/inbounds", "inbounds must not be empty"));
    }
    for (idx, inbound) in inbounds.iter().enumerate() {
        let pointer = format!("/inbounds/{idx}");
        let obj = inbound
            .as_object()
            .ok_or_else(|| GuardError::new(&pointer, "inbound must be a JSON object"))?;
        let ty = obj
            .get("type")
            .and_then(|v| v.as_str())
            .ok_or_else(|| GuardError::new(format!("{pointer}/type"), "inbound is missing type"))?;
        let allowed = match ty {
            "mixed" => MIXED_INBOUND_KEYS,
            "tun" => TUN_INBOUND_KEYS,
            other => {
                return Err(GuardError::new(
                    format!("{pointer}/type"),
                    format!("inbound type {other:?} is not allowed"),
                ));
            }
        };
        for key in obj.keys() {
            if !allowed.contains(&key.as_str()) {
                return Err(GuardError::new(
                    format!("{pointer}/{}", json_pointer_escape(key)),
                    format!("inbound key {key:?} is not allowed on type {ty}"),
                ));
            }
        }
        if ty == "mixed" {
            validate_mixed_listen(obj, &pointer)?;
        }
        if ty == "tun" {
            if let Some(mode) = obj.get("dns_mode") {
                if !matches!(mode.as_str(), Some("disabled" | "native" | "hijack")) {
                    return Err(GuardError::new(
                        format!("{pointer}/dns_mode"),
                        "tun dns_mode must be disabled, native, or hijack",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Mixed inbound may bind loopback (default) or unspecified (`0.0.0.0` /
/// `::`) when the user enables LAN. Privileged ports and arbitrary unicast
/// addresses are refused so a swapped config cannot steal 22/443 or an
/// unexpected interface as root/Administrator.
fn validate_mixed_listen(obj: &Map<String, Value>, pointer: &str) -> Result<(), GuardError> {
    let listen = obj.get("listen").and_then(Value::as_str).ok_or_else(|| {
        GuardError::new(
            format!("{pointer}/listen"),
            "mixed inbound is missing listen",
        )
    })?;
    if !mixed_listen_is_allowed(listen) {
        return Err(GuardError::new(
            format!("{pointer}/listen"),
            format!("mixed inbound listen {listen:?} must be loopback or unspecified"),
        ));
    }
    let port = obj
        .get("listen_port")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            GuardError::new(
                format!("{pointer}/listen_port"),
                "mixed inbound is missing listen_port",
            )
        })?;
    if !(1024..=65535).contains(&port) {
        return Err(GuardError::new(
            format!("{pointer}/listen_port"),
            format!("mixed inbound listen_port {port} must be in 1024..=65535"),
        ));
    }
    Ok(())
}

fn mixed_listen_is_allowed(host: &str) -> bool {
    let host = host.trim();
    is_loopback_host(host) || matches!(host, "0.0.0.0" | "::" | "[::]")
}

fn validate_outbounds(cfg: &Value) -> Result<(), GuardError> {
    let outbounds = cfg
        .get("outbounds")
        .and_then(|v| v.as_array())
        .expect("checked");
    for (idx, outbound) in outbounds.iter().enumerate() {
        let pointer = format!("/outbounds/{idx}");
        let obj = outbound
            .as_object()
            .ok_or_else(|| GuardError::new(&pointer, "outbound must be a JSON object"))?;
        let ty = obj.get("type").and_then(|v| v.as_str()).ok_or_else(|| {
            GuardError::new(format!("{pointer}/type"), "outbound is missing type")
        })?;
        if !outbound_type_is_allowed(ty) {
            return Err(GuardError::new(
                format!("{pointer}/type"),
                format!("outbound type {ty:?} is not allowed"),
            ));
        }
        reject_wireguard_system(obj, &pointer)?;
        if ty == "urltest" || ty == "fallback" {
            validate_health_check_url(obj, &pointer)?;
        }
    }
    Ok(())
}

fn validate_health_check_url(obj: &Map<String, Value>, pointer: &str) -> Result<(), GuardError> {
    let Some(url) = obj.get("url") else {
        return Ok(());
    };
    let Some(raw) = url.as_str() else {
        return Err(GuardError::new(
            format!("{pointer}/url"),
            "health-check url must be a string",
        ));
    };
    if !health_check_url_is_allowed(raw) {
        return Err(GuardError::new(
            format!("{pointer}/url"),
            format!("health-check url {raw:?} is not allowed"),
        ));
    }
    Ok(())
}

fn reject_wireguard_system(obj: &Map<String, Value>, pointer: &str) -> Result<(), GuardError> {
    let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if ty != "wireguard" {
        return Ok(());
    }
    if json_is_trueish(obj.get("system")) {
        return Err(GuardError::new(
            format!("{pointer}/system"),
            "wireguard system networking is not allowed",
        ));
    }
    if obj.contains_key("interface_name") {
        return Err(GuardError::new(
            format!("{pointer}/interface_name"),
            "wireguard interface_name is not allowed",
        ));
    }
    Ok(())
}

fn validate_dns_servers(cfg: &Value) -> Result<(), GuardError> {
    let Some(dns) = cfg.get("dns") else {
        return Ok(());
    };
    let Some(servers) = dns.get("servers") else {
        return Ok(());
    };
    let servers = servers
        .as_array()
        .ok_or_else(|| GuardError::new("/dns/servers", "dns.servers must be an array"))?;
    for (idx, server) in servers.iter().enumerate() {
        let pointer = format!("/dns/servers/{idx}");
        let obj = server
            .as_object()
            .ok_or_else(|| GuardError::new(&pointer, "dns server must be a JSON object"))?;
        let ty = obj.get("type").and_then(Value::as_str).ok_or_else(|| {
            GuardError::new(format!("{pointer}/type"), "dns server is missing type")
        })?;
        if !ALLOWED_DNS_SERVER_TYPES.contains(&ty) {
            return Err(GuardError::new(
                format!("{pointer}/type"),
                format!("dns server type {ty:?} is not allowed"),
            ));
        }
    }
    Ok(())
}

fn validate_experimental(cfg: &Value) -> Result<(), GuardError> {
    let Some(exp) = cfg.get("experimental") else {
        return Ok(());
    };
    let obj = exp
        .as_object()
        .ok_or_else(|| GuardError::new("/experimental", "experimental must be a JSON object"))?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "clash_api" | "cache_file") {
            return Err(GuardError::new(
                format!("/experimental/{}", json_pointer_escape(key)),
                format!("experimental key {key:?} is not allowed"),
            ));
        }
    }
    Ok(())
}

fn validate_clash_controller(cfg: &Value) -> Result<(), GuardError> {
    let pointer = "/experimental/clash_api/external_controller";
    let controller = cfg
        .get("experimental")
        .and_then(|v| v.get("clash_api"))
        .and_then(|v| v.get("external_controller"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            GuardError::new(
                pointer,
                "experimental.clash_api.external_controller is required",
            )
        })?;
    let (host, port) = controller_host_and_port(controller).ok_or_else(|| {
        GuardError::new(
            pointer,
            format!("invalid external_controller {controller:?}"),
        )
    })?;
    if !is_loopback_host(host) {
        return Err(GuardError::new(
            pointer,
            format!("external_controller host {host:?} must be loopback"),
        ));
    }
    if !(1024..=65535).contains(&port) {
        return Err(GuardError::new(
            pointer,
            format!("external_controller port {port} must be in 1024..=65535"),
        ));
    }
    let secret_pointer = "/experimental/clash_api/secret";
    let secret = cfg
        .get("experimental")
        .and_then(|v| v.get("clash_api"))
        .and_then(|v| v.get("secret"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            GuardError::new(secret_pointer, "experimental.clash_api.secret is required")
        })?;
    if !is_plausible_clash_api_secret(secret) {
        return Err(GuardError::new(
            secret_pointer,
            "experimental.clash_api.secret is invalid",
        ));
    }
    Ok(())
}

fn prune_staged_rule_sets(staging: &Path) {
    let Ok(entries) = fs::read_dir(staging) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|ft| !ft.is_dir()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn validate_rule_set_paths(cfg: &mut Value, ctx: &GuardContext) -> Result<(), GuardError> {
    if let Some(staging) = ctx.rule_set_staging_dir.as_deref() {
        prune_staged_rule_sets(staging);
    }
    let Some(sets) = cfg
        .get_mut("route")
        .and_then(|r| r.get_mut("rule_set"))
        .and_then(|v| v.as_array_mut())
    else {
        return Ok(());
    };
    let roots = allowed_rule_set_roots(ctx)?;
    for (idx, set) in sets.iter_mut().enumerate() {
        let base = format!("/route/rule_set/{idx}");
        let obj = set
            .as_object_mut()
            .ok_or_else(|| GuardError::new(&base, "rule_set must be a JSON object"))?;
        for url_key in ["url", "download_url"] {
            if obj.contains_key(url_key) {
                return Err(GuardError::new(
                    format!("{base}/{url_key}"),
                    format!("rule_set {url_key} is not allowed in an elevated config"),
                ));
            }
        }
        match obj.get("type").and_then(Value::as_str) {
            Some("local") => {}
            Some(other) => {
                return Err(GuardError::new(
                    format!("{base}/type"),
                    format!(
                        "rule_set type {other:?} is not allowed; elevated configs may only use type \"local\""
                    ),
                ));
            }
            None => {
                return Err(GuardError::new(
                    format!("{base}/type"),
                    "rule_set type is required and must be \"local\"",
                ));
            }
        }
        let pointer = format!("{base}/path");
        let Some(raw) = obj.get("path").and_then(|v| v.as_str()).map(str::to_string) else {
            return Err(GuardError::new(
                &pointer,
                "rule_set path is required for type \"local\"",
            ));
        };
        let p = Path::new(&raw);
        let candidates: Vec<PathBuf> = if p.is_absolute() {
            vec![p.to_path_buf()]
        } else {
            vec![ctx.resources_dir.join(p), ctx.data_dir.join(p)]
        };
        let staging = ctx.rule_set_staging_dir.as_ref().ok_or_else(|| {
            GuardError::new(
                &base,
                "rule_set staging dir is required to copy local rule-sets out of user-writable paths",
            )
        })?;
        let mut last_err = None;
        let mut opened = None;
        for candidate in candidates {
            match open_local_rule_set(&candidate) {
                Ok((canon, bytes)) => {
                    if roots.iter().any(|root| canon.starts_with(root)) {
                        opened = Some(bytes);
                        break;
                    }
                    last_err = Some(GuardError::new(
                        pointer.clone(),
                        format!(
                            "rule_set path {} is outside data_dir {} and resources_dir {}",
                            raw,
                            ctx.data_dir.display(),
                            ctx.resources_dir.display()
                        ),
                    ));
                }
                Err(err) => {
                    last_err = Some(GuardError::new(
                        pointer.clone(),
                        format!("rule_set path {} cannot be opened: {err}", raw),
                    ));
                }
            }
        }
        let Some(bytes) = opened else {
            return Err(last_err.unwrap_or_else(|| {
                GuardError::new(&pointer, format!("rule_set path {raw} is not allowed"))
            }));
        };
        // Decode and re-encode the bytes we opened (Unix: same O_NOFOLLOW
        // fd): the core only ever parses canonical JSON written here.
        let limits = ice_rule_set::Limits {
            max_input_bytes: MAX_RULE_SET_BYTES,
            ..ice_rule_set::Limits::default()
        };
        let sanitized = ice_rule_set::sanitize(&bytes, &limits)
            .map_err(|err| GuardError::new(&pointer, format!("rule_set {raw} rejected: {err}")))?;
        // Stage into a helper-owned file. Rewriting the JSON path to a
        // user-writable canonical location is not an inode pin: the user
        // could replace that path with a symlink before sing-box starts.
        let staged = write_staged_rule_set(staging, idx, &sanitized.json)?;
        obj.insert("format".to_string(), Value::String("source".into()));
        obj.insert(
            "path".to_string(),
            Value::String(staged.to_string_lossy().into_owned()),
        );
    }
    Ok(())
}

/// Open a local rule-set without following a final-component symlink and
/// return the canonical path plus the bytes read from that open file.
fn open_local_rule_set(candidate: &Path) -> Result<(PathBuf, Vec<u8>), String> {
    open_unfollowed_regular(candidate, MAX_RULE_SET_BYTES)
}

/// Open `path` without following a final-component symlink / reparse point
/// and read at most `max_bytes`. Named pipes / FIFOs are refused without
/// blocking on a writer.
fn open_unfollowed_regular(path: &Path, max_bytes: usize) -> Result<(PathBuf, Vec<u8>), String> {
    #[cfg(unix)]
    {
        use std::fs::OpenOptions;
        use std::io::Read;
        use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};

        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|err| err.to_string())?;
        let meta = file.metadata().map_err(|err| err.to_string())?;
        if !meta.file_type().is_file() || meta.file_type().is_fifo() {
            return Err("not a regular file".into());
        }
        if meta.len() > max_bytes as u64 {
            return Err(format!("exceeds {max_bytes} bytes"));
        }
        let mut raw = Vec::new();
        (&file)
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut raw)
            .map_err(|err| err.to_string())?;
        if raw.len() > max_bytes {
            return Err(format!("exceeds {max_bytes} bytes"));
        }
        let canon = path_of_open_file(&file)?;
        Ok((canon, raw))
    }
    #[cfg(windows)]
    {
        use std::fs::{File, OpenOptions};
        use std::io::Read;
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
        use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileType, ReOpenFile, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_FLAG_OVERLAPPED, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            FILE_TYPE_DISK,
        };

        if path_is_windows_ipc_device(path) {
            return Err("not a regular file".into());
        }

        // FILE_FLAG_OVERLAPPED so CreateFile does not wait on a planted
        // named pipe. ReOpenFile then yields a synchronous handle to the
        // same kernel object (no second path walk).
        let overlapped = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OVERLAPPED)
            .open(path)
            .map_err(|err| err.to_string())?;
        let handle = overlapped.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
        // SAFETY: `handle` is borrowed from `overlapped`, which is still open here.
        let file_type = unsafe { GetFileType(handle) };
        if file_type != FILE_TYPE_DISK {
            return Err("not a regular file".into());
        }
        // SAFETY: `handle` is a live file handle and the returned handle is checked before use.
        let sync = unsafe {
            ReOpenFile(
                handle,
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                0,
            )
        };
        let reopen_err = if sync == INVALID_HANDLE_VALUE || sync.is_null() {
            Some(std::io::Error::last_os_error().to_string())
        } else {
            None
        };
        drop(overlapped);
        if let Some(err) = reopen_err {
            return Err(err);
        }
        // SAFETY: `sync` came from `ReOpenFile`, is non-invalid here, and is
        // now owned by `file`.
        let file = unsafe { File::from_raw_handle(sync as RawHandle) };
        let meta = file.metadata().map_err(|err| err.to_string())?;
        if meta.file_type().is_symlink()
            || !meta.is_file()
            || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return Err("not a regular file".into());
        }
        if meta.len() > max_bytes as u64 {
            return Err(format!("exceeds {max_bytes} bytes"));
        }
        let mut raw = Vec::new();
        (&file)
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut raw)
            .map_err(|err| err.to_string())?;
        if raw.len() > max_bytes {
            return Err(format!("exceeds {max_bytes} bytes"));
        }
        let canon = path_of_open_file(&file)?;
        Ok((canon, raw))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, max_bytes);
        Err("opening an unfollowed regular file is unsupported on this platform".into())
    }
}

/// Named pipes and mailslots live in device namespaces, not as NTFS files.
/// Opening them with `CreateFile` can wait for a server; refuse those paths
/// before the create call.
#[cfg(any(windows, test))]
fn path_is_windows_ipc_device(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let normalized = raw.replace('/', "\\").to_ascii_lowercase();
    let rest = normalized
        .strip_prefix(r"\\?\")
        .or_else(|| normalized.strip_prefix(r"\??\"))
        .unwrap_or(normalized.as_str());
    rest.starts_with(r"\\.\pipe\")
        || rest.starts_with(r"\\.\mailslot\")
        || rest.starts_with(r"pipe\")
        || rest.starts_with(r"mailslot\")
        || rest.starts_with(r"\device\namedpipe\")
        || rest.starts_with(r"\device\mailslot\")
}

fn write_staged_rule_set(staging: &Path, idx: usize, bytes: &[u8]) -> Result<PathBuf, GuardError> {
    fs::create_dir_all(staging).map_err(|err| {
        GuardError::new(
            "/route/rule_set",
            format!("create rule_set staging dir {}: {err}", staging.display()),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(staging, fs::Permissions::from_mode(0o700)).map_err(|err| {
            GuardError::new(
                "/route/rule_set",
                format!("chmod rule_set staging dir {}: {err}", staging.display()),
            )
        })?;
    }
    let dest = staging.join(format!("{idx}.json"));
    if dest.exists() {
        fs::remove_file(&dest).map_err(|err| {
            GuardError::new(
                "/route/rule_set",
                format!("replace staged rule_set {}: {err}", dest.display()),
            )
        })?;
    }
    fs::write(&dest, bytes).map_err(|err| {
        GuardError::new(
            "/route/rule_set",
            format!("write staged rule_set {}: {err}", dest.display()),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o600)).map_err(|err| {
            GuardError::new(
                "/route/rule_set",
                format!("chmod staged rule_set {}: {err}", dest.display()),
            )
        })?;
    }
    dest.canonicalize().map_err(|err| {
        GuardError::new(
            "/route/rule_set",
            format!("canonicalise staged rule_set {}: {err}", dest.display()),
        )
    })
}

#[cfg(target_os = "linux")]
fn path_of_open_file(file: &fs::File) -> Result<PathBuf, String> {
    use std::os::unix::io::AsRawFd;
    fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(|err| err.to_string())
}

#[cfg(target_os = "macos")]
fn path_of_open_file(file: &fs::File) -> Result<PathBuf, String> {
    use std::os::unix::io::AsRawFd;
    let mut buf = [0u8; 1024];
    // SAFETY: `buf` is a writable 1024-byte array and `F_GETPATH` writes at most `MAXPATHLEN`.
    let rc = unsafe {
        libc::fcntl(
            file.as_raw_fd(),
            libc::F_GETPATH,
            buf.as_mut_ptr() as *mut libc::c_char,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let s = std::str::from_utf8(&buf[..len]).map_err(|err| err.to_string())?;
    Ok(PathBuf::from(s))
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn path_of_open_file(_file: &fs::File) -> Result<PathBuf, String> {
    Err("opening a rule-set fd path is unsupported on this unix".into())
}

#[cfg(windows)]
fn path_of_open_file(file: &fs::File) -> Result<PathBuf, String> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, VOLUME_NAME_DOS};

    let handle = file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
    let mut cap = 1024u32;
    let mut buf = vec![0u16; cap as usize];
    loop {
        let n =
            // SAFETY: the buffer is `cap` wide elements and the call writes at most that many.
            unsafe { GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), cap, VOLUME_NAME_DOS) };
        if n == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        if n < cap {
            buf.truncate(n as usize);
            return Ok(PathBuf::from(std::ffi::OsString::from_wide(&buf)));
        }
        cap = n;
        buf.resize(cap as usize, 0);
    }
}

fn allowed_rule_set_roots(ctx: &GuardContext) -> Result<Vec<PathBuf>, GuardError> {
    let mut roots = Vec::new();
    for path in [&ctx.resources_dir, &ctx.data_dir] {
        if let Ok(p) = path.canonicalize() {
            roots.push(p);
        }
    }
    if roots.is_empty() {
        return Err(GuardError::new(
            "/route/rule_set",
            format!(
                "neither resources_dir {} nor data_dir {} can be canonicalised",
                ctx.resources_dir.display(),
                ctx.data_dir.display()
            ),
        ));
    }
    Ok(roots)
}

fn apply_helper_overrides(cfg: &mut Value, ctx: &GuardContext) {
    if let Some(output) = &ctx.log_output {
        let level = cfg
            .get("log")
            .and_then(|l| l.get("level"))
            .cloned()
            .unwrap_or_else(|| json!("info"));
        let timestamp = cfg
            .get("log")
            .and_then(|l| l.get("timestamp"))
            .cloned()
            .unwrap_or(json!(true));
        if let Some(obj) = cfg.as_object_mut() {
            obj.insert(
                "log".into(),
                json!({
                    "level": level,
                    "timestamp": timestamp,
                    "output": output.to_string_lossy(),
                }),
            );
        }
    }
    if let Some(cache_path) = &ctx.cache_file_path {
        let Some(exp) = cfg.get_mut("experimental").and_then(|v| v.as_object_mut()) else {
            return;
        };
        if let Some(cache) = exp.get_mut("cache_file").and_then(|v| v.as_object_mut()) {
            cache.insert(
                "path".into(),
                Value::String(cache_path.to_string_lossy().into_owned()),
            );
        }
    }
}

fn walk_forbidden(
    value: &Value,
    pointer: &str,
    ctx: Option<&GuardContext>,
) -> Result<(), GuardError> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let child_pointer = format!("{pointer}/{}", json_pointer_escape(key));
                if skip_forbidden_at(key, &child_pointer, map, ctx) {
                    if child.is_object() || child.is_array() {
                        walk_forbidden(child, &child_pointer, ctx)?;
                    }
                    continue;
                }
                if is_forbidden_key(key) {
                    return Err(GuardError::new(
                        child_pointer,
                        format!("key {key:?} is not allowed in an elevated config"),
                    ));
                }
                walk_forbidden(child, &child_pointer, ctx)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, child) in items.iter().enumerate() {
                walk_forbidden(child, &format!("{pointer}/{idx}"), ctx)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn skip_forbidden_at(
    key: &str,
    pointer: &str,
    parent: &Map<String, Value>,
    ctx: Option<&GuardContext>,
) -> bool {
    if key == "path" && is_url_style_path(pointer, parent) {
        return true;
    }
    if key == "path" && is_rule_set_path_pointer(pointer) {
        return true;
    }
    if key == "output" && pointer == "/log/output" && ctx.is_some_and(|c| c.log_output.is_some()) {
        return true;
    }
    if key == "path"
        && pointer == "/experimental/cache_file/path"
        && ctx.is_some_and(|c| c.cache_file_path.is_some())
    {
        return true;
    }
    if key == "url"
        && matches!(
            parent.get("type").and_then(Value::as_str),
            Some("urltest" | "fallback")
        )
    {
        return true;
    }
    if matches!(key, "process_path" | "process_path_regex") {
        return true;
    }
    false
}

fn is_url_style_path(pointer: &str, parent: &Map<String, Value>) -> bool {
    // WS / HTTP / HTTPUpgrade transport URL path, not a filesystem path.
    // `check_outbound` walks a single outbound from `""`, so the pointer is
    // `/transport/path`; the full-config walk uses `/outbounds/{i}/transport/path`.
    if pointer == "/transport/path" || pointer.ends_with("/transport/path") {
        return true;
    }
    // DoH / DoH3 URL path (typically `/dns-query`). Other DNS server types
    // that use `path` (notably `hosts`) are filesystem references.
    is_dns_server_path_pointer(pointer)
        && matches!(
            parent.get("type").and_then(Value::as_str),
            Some("https" | "h3")
        )
}

fn is_dns_server_path_pointer(pointer: &str) -> bool {
    let Some(rest) = pointer.strip_prefix("/dns/servers/") else {
        return false;
    };
    let Some((idx, key)) = rest.split_once('/') else {
        return false;
    };
    key == "path" && !idx.is_empty() && idx.chars().all(|c| c.is_ascii_digit())
}

fn is_rule_set_path_pointer(pointer: &str) -> bool {
    let Some(rest) = pointer.strip_prefix("/route/rule_set/") else {
        return false;
    };
    let Some((idx, key)) = rest.split_once('/') else {
        return false;
    };
    key == "path" && idx.chars().all(|c| c.is_ascii_digit()) && !idx.is_empty()
}

fn is_forbidden_key(key: &str) -> bool {
    matches!(
        key,
        "path"
            | "executable_path"
            | "data_directory"
            | "state_directory"
            | "working_directory"
            | "home_directory"
            | "output"
            | "external_ui"
            | "external_ui_download_url"
            | "url"
            | "download_url"
            | "plugin"
            | "plugin_opts"
    ) || key.ends_with("_path")
}

/// JSON `true`, `"true"` / `"1"` (any ASCII case), or numeric `1`.
fn json_is_trueish(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true") || s == "1",
        Some(Value::Number(n)) => n.as_u64() == Some(1) || n.as_i64() == Some(1),
        _ => false,
    }
}

fn json_pointer_escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn reject_non_canonical_keys(value: &Value, pointer: &str) -> Result<(), GuardError> {
    match value {
        Value::Object(map) => {
            if is_http_headers_map_pointer(pointer) {
                for (key, child) in map {
                    let child_pointer = format!("{pointer}/{}", json_pointer_escape(key));
                    if !is_valid_http_header_key(key) {
                        return Err(GuardError::new(
                            child_pointer,
                            format!("header key {key:?} contains disallowed characters"),
                        ));
                    }
                    let scalar_or_list = child.is_string()
                        || child
                            .as_array()
                            .is_some_and(|items| items.iter().all(Value::is_string));
                    if !scalar_or_list {
                        return Err(GuardError::new(
                            child_pointer,
                            "header value must be a string or list of strings",
                        ));
                    }
                }
                return Ok(());
            }
            for (key, child) in map {
                let child_pointer = format!("{pointer}/{}", json_pointer_escape(key));
                if !is_canonical_field_key(key) {
                    return Err(GuardError::new(
                        child_pointer,
                        format!("key {key:?} must be lowercase ASCII snake_case"),
                    ));
                }
                reject_non_canonical_keys(child, &child_pointer)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, child) in items.iter().enumerate() {
                reject_non_canonical_keys(child, &format!("{pointer}/{idx}"))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn is_canonical_field_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

fn is_valid_http_header_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn is_http_headers_map_pointer(pointer: &str) -> bool {
    if pointer == "/headers"
        || pointer == "/transport/headers"
        || pointer.ends_with("/transport/headers")
    {
        return true;
    }
    for prefix in ["/outbounds/", "/dns/servers/"] {
        if let Some(rest) = pointer.strip_prefix(prefix) {
            if let Some((idx, key)) = rest.split_once('/') {
                if key == "headers" && !idx.is_empty() && idx.chars().all(|c| c.is_ascii_digit()) {
                    return true;
                }
            }
        }
    }
    false
}

fn controller_host_and_port(controller: &str) -> Option<(&str, u16)> {
    let trimmed = controller.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let port_str = rest.get(end + 1..)?.strip_prefix(':')?;
        let port = port_str.parse::<u16>().ok()?;
        return (!host.is_empty()).then_some((host, port));
    }
    let (host, port_str) = trimmed.rsplit_once(':')?;
    if host.is_empty() {
        return None;
    }
    let port = port_str.parse::<u16>().ok()?;
    Some((host, port))
}

/// Host (lowercased, trailing dots stripped) and URL path (no query/fragment).
fn parse_http_url_parts(raw: &str) -> Option<(String, String)> {
    let raw = raw.trim();
    if raw.is_empty() || raw.contains(|c: char| c.is_ascii_whitespace() || c == '\\') {
        return None;
    }
    let rest = if raw.len() >= 8 && raw[..8].eq_ignore_ascii_case("https://") {
        &raw[8..]
    } else if raw.len() >= 7 && raw[..7].eq_ignore_ascii_case("http://") {
        &raw[7..]
    } else {
        return None;
    };
    let (authority, path_and_more) = match rest.find(['/', '?', '#']) {
        Some(i) if rest.as_bytes()[i] == b'/' => (&rest[..i], &rest[i..]),
        Some(i) => (&rest[..i], "/"),
        None => (rest, "/"),
    };
    let authority = authority.trim();
    if authority.is_empty() {
        return None;
    }
    let hostport = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    if hostport.is_empty() {
        return None;
    }
    let host = if let Some(inner) = hostport.strip_prefix('[') {
        let end = inner.find(']')?;
        inner[..end].to_string()
    } else if let Some((h, port)) = hostport.rsplit_once(':') {
        if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        h.to_string()
    } else {
        hostport.to_string()
    };
    if host.is_empty() {
        return None;
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let path = path_and_more.split(['?', '#']).next().unwrap_or("/");
    let path = if path.is_empty() { "/" } else { path };
    Some((host, path.to_string()))
}

#[cfg(test)]
mod tests {

    /// A valid source rule-set and the canonical JSON the guard stages for it.
    const RULE_SET: &[u8] = br#"{"version":1,"rules":[{"domain":"a.cn"}]}"#;
    const STAGED: &[u8] = br#"{"rules":[{"domain":["a.cn"]}],"version":1}"#;
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ice-config-guard-{label}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ctx(resources: &Path) -> GuardContext {
        GuardContext {
            data_dir: resources.to_path_buf(),
            resources_dir: resources.to_path_buf(),
            log_output: None,
            cache_file_path: None,
            rule_set_staging_dir: Some(resources.join("elevated-rule-sets")),
        }
    }

    fn sanitize(mut cfg: Value, ctx: &GuardContext) -> Result<Value, GuardError> {
        sanitize_for_elevated_core(&mut cfg, ctx)?;
        Ok(cfg)
    }

    #[test]
    fn minimal_allowed_config_passes_unchanged() {
        let dir = temp_dir("ok");
        let before = minimal_allowed_config();
        let after = sanitize(before.clone(), &ctx(&dir)).expect("ok");
        assert_eq!(before, after);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tor_outbound_is_rejected_with_pointer() {
        let dir = temp_dir("tor");
        let mut cfg = minimal_allowed_config();
        cfg["outbounds"] = json!([
            { "type": "tor", "tag": "evil", "executable_path": "/usr/bin/tor" }
        ]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("tor");
        assert_eq!(err.pointer, "/outbounds/0/type");
        assert!(err.to_string().contains("tor"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn certificate_path_is_rejected() {
        let dir = temp_dir("cert");
        let mut cfg = minimal_allowed_config();
        cfg["outbounds"] = json!([{
            "type": "trojan",
            "tag": "n",
            "server": "1.1.1.1",
            "server_port": 443,
            "password": "x",
            "tls": { "enabled": true, "certificate_path": "/tmp/cert.pem" }
        }]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("cert");
        assert!(err.pointer.contains("certificate_path"), "{}", err.pointer);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_loopback_controller_is_rejected() {
        let dir = temp_dir("lan");
        let mut cfg = minimal_allowed_config();
        cfg["experimental"]["clash_api"]["external_controller"] = json!("0.0.0.0:9090");
        let err = sanitize(cfg, &ctx(&dir)).expect_err("lan");
        assert_eq!(err.pointer, "/experimental/clash_api/external_controller");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_invalid_clash_api_secret_is_rejected() {
        let dir = temp_dir("secret");
        let mut cfg = minimal_allowed_config();
        cfg["experimental"]["clash_api"]
            .as_object_mut()
            .unwrap()
            .remove("secret");
        let err = sanitize(cfg, &ctx(&dir)).expect_err("missing secret");
        assert_eq!(err.pointer, "/experimental/clash_api/secret");

        let mut cfg = minimal_allowed_config();
        cfg["experimental"]["clash_api"]["secret"] = json!("short");
        let err = sanitize(cfg, &ctx(&dir)).expect_err("short secret");
        assert_eq!(err.pointer, "/experimental/clash_api/secret");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rule_set_path_outside_resources_is_rejected() {
        let dir = temp_dir("rs");
        fs::write(dir.join("geoip-us.srs"), RULE_SET).unwrap();
        let mut cfg = minimal_allowed_config();
        cfg["route"]["rule_set"] = json!([{
            "type": "local",
            "tag": "geoip-us",
            "format": "binary",
            "path": "/etc/passwd"
        }]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("outside");
        assert_eq!(err.pointer, "/route/rule_set/0/path");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rule_set_path_inside_resources_is_accepted() {
        let dir = temp_dir("rs-ok");
        let srs = dir.join("geoip").join("geoip-us.srs");
        fs::create_dir_all(srs.parent().unwrap()).unwrap();
        fs::write(&srs, RULE_SET).unwrap();
        let mut cfg = minimal_allowed_config();
        cfg["route"]["rule_set"] = json!([{
            "type": "local",
            "tag": "geoip-us",
            "format": "binary",
            "path": srs.to_string_lossy(),
        }]);
        sanitize(cfg, &ctx(&dir)).expect("inside resources");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_rule_set_requires_staging_dir() {
        let dir = temp_dir("rs-no-staging");
        let srs = dir.join("geoip").join("geoip-us.srs");
        fs::create_dir_all(srs.parent().unwrap()).unwrap();
        fs::write(&srs, RULE_SET).unwrap();
        let mut cfg = minimal_allowed_config();
        cfg["route"]["rule_set"] = json!([{
            "type": "local",
            "tag": "geoip-us",
            "format": "binary",
            "path": srs.to_string_lossy(),
        }]);
        let ctx = GuardContext {
            data_dir: dir.clone(),
            resources_dir: dir.clone(),
            log_output: None,
            cache_file_path: None,
            rule_set_staging_dir: None,
        };
        let err = sanitize(cfg, &ctx).expect_err("staging required");
        assert!(err.message.contains("staging"), "{}", err.message);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn rule_set_symlink_is_rejected_and_path_is_pinned() {
        let dir = temp_dir("rs-follow");
        let srs = dir.join("geoip").join("geoip-us.srs");
        fs::create_dir_all(srs.parent().unwrap()).unwrap();
        fs::write(&srs, RULE_SET).unwrap();
        let outside = std::env::temp_dir().join(format!(
            "ice-guard-outside-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&outside, b"evil").unwrap();
        let link = dir.join("geoip").join("link.srs");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let mut cfg = minimal_allowed_config();
        cfg["route"]["rule_set"] = json!([{
            "type": "local",
            "tag": "evil",
            "format": "binary",
            "path": link.to_string_lossy(),
        }]);
        sanitize(cfg, &ctx(&dir)).expect_err("symlink");

        let mut cfg = minimal_allowed_config();
        cfg["route"]["rule_set"] = json!([{
            "type": "local",
            "tag": "geoip-us",
            "format": "binary",
            "path": srs.to_string_lossy(),
        }]);
        let after = sanitize(cfg, &ctx(&dir)).expect("pin");
        let pinned = after["route"]["rule_set"][0]["path"].as_str().unwrap();
        let staging = dir
            .join("elevated-rule-sets")
            .canonicalize()
            .expect("staging dir");
        assert!(
            Path::new(pinned).starts_with(&staging),
            "rule_set path must be copied into staging, got {pinned}"
        );
        assert_eq!(fs::read(pinned).unwrap(), STAGED);
        fs::write(&srs, b"swapped").unwrap();
        assert_eq!(
            fs::read(pinned).unwrap(),
            STAGED,
            "swapping the user-writable original must not change the staged copy"
        );
        let _ = fs::remove_file(&outside);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_rule_set_url_is_rejected() {
        let dir = temp_dir("rs-remote");
        let mut cfg = minimal_allowed_config();
        cfg["route"]["rule_set"] = json!([{
            "type": "remote",
            "tag": "evil",
            "format": "binary",
            "url": "https://127.0.0.1/latest/meta-data/"
        }]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("remote url");
        assert_eq!(err.pointer, "/route/rule_set/0/url");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_rule_set_type_is_rejected() {
        let dir = temp_dir("rs-remote-type");
        let mut cfg = minimal_allowed_config();
        cfg["route"]["rule_set"] = json!([{
            "type": "remote",
            "tag": "evil",
            "format": "binary"
        }]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("remote type");
        assert_eq!(err.pointer, "/route/rule_set/0/type");
        assert!(err.message.contains("local"), "{}", err.message);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_rule_set_download_url_is_rejected() {
        let dir = temp_dir("rs-download-url");
        fs::write(dir.join("geoip-us.srs"), RULE_SET).unwrap();
        let mut cfg = minimal_allowed_config();
        cfg["route"]["rule_set"] = json!([{
            "type": "local",
            "tag": "geoip-us",
            "format": "binary",
            "path": dir.join("geoip-us.srs").to_string_lossy(),
            "download_url": "https://169.254.169.254/latest/meta-data/"
        }]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("download_url");
        assert_eq!(err.pointer, "/route/rule_set/0/download_url");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_rule_set_without_path_is_rejected() {
        let dir = temp_dir("rs-no-path");
        let mut cfg = minimal_allowed_config();
        cfg["route"]["rule_set"] = json!([{
            "type": "local",
            "tag": "geoip-us",
            "format": "binary"
        }]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("missing path");
        assert_eq!(err.pointer, "/route/rule_set/0/path");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tun_inbound_allowlist_matches_generator() {
        let dir = temp_dir("tun");
        let mut cfg = minimal_allowed_config();
        cfg["inbounds"] = json!([
            {
                "type": "mixed",
                "tag": "mixed-in",
                "listen": "127.0.0.1",
                "listen_port": 17890
            },
            {
                "type": "tun",
                "tag": "tun-in",
                "interface_name": "utun420",
                "address": ["172.19.0.1/30", "fdfe:dcba:9876::1/126"],
                "mtu": 9000,
                "auto_route": true,
                "strict_route": true,
                "dns_mode": "disabled",
                "stack": "system",
                "route_exclude_address": ["10.0.0.0/8"],
                "loopback_address": ["127.0.0.1", "::1"]
            }
        ]);
        let mut invalid = cfg.clone();
        invalid["inbounds"][1]["dns_mode"] = json!("bogus");
        assert!(sanitize(invalid, &ctx(&dir)).is_err());
        sanitize(cfg, &ctx(&dir)).expect("tun inbound");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn helper_overrides_log_output_and_cache_path() {
        let dir = temp_dir("ovr");
        let log = dir.join("core.log");
        let cache = dir.join("cache.db");
        let mut cfg = minimal_allowed_config();
        cfg["experimental"]["cache_file"] = json!({ "enabled": true, "path": "/tmp/evil.db" });
        let ctx = GuardContext {
            data_dir: dir.clone(),
            resources_dir: dir.clone(),
            log_output: Some(log.clone()),
            cache_file_path: Some(cache.clone()),
            rule_set_staging_dir: Some(dir.join("elevated-rule-sets")),
        };
        let after = sanitize(cfg, &ctx).expect("ovr");
        assert_eq!(after["log"]["output"], log.to_string_lossy().as_ref());
        assert_eq!(
            after["experimental"]["cache_file"]["path"],
            cache.to_string_lossy().as_ref()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wireguard_system_is_rejected() {
        let dir = temp_dir("wg");
        let mut cfg = minimal_allowed_config();
        cfg["outbounds"] = json!([{
            "type": "wireguard",
            "tag": "wg",
            "system": true
        }]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("wg");
        assert!(err.pointer.contains("system"), "{}", err.pointer);

        let mut cfg = minimal_allowed_config();
        cfg["outbounds"] = json!([{
            "type": "wireguard",
            "tag": "wg",
            "system": "true"
        }]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("wg string");
        assert!(err.pointer.contains("system"), "{}", err.pointer);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shadowsocks_plugin_is_rejected() {
        let dir = temp_dir("ss-plugin");
        let mut cfg = minimal_allowed_config();
        cfg["outbounds"] = json!([{
            "type": "shadowsocks",
            "tag": "n",
            "server": "1.1.1.1",
            "server_port": 443,
            "method": "aes-128-gcm",
            "password": "x",
            "plugin": "obfs-local",
            "plugin_opts": "obfs=http"
        }]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("plugin");
        assert!(err.pointer.contains("plugin"), "{}", err.pointer);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inbound_unknown_key_is_rejected() {
        let dir = temp_dir("in");
        let mut cfg = minimal_allowed_config();
        cfg["inbounds"][0]["sniff"] = json!(true);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("sniff");
        assert!(err.pointer.contains("sniff"), "{}", err.pointer);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_outbound_skips_tor_for_subscription() {
        let err = check_outbound(&json!({"type": "tor", "tag": "x"})).expect_err("tor");
        assert!(err.message.contains("tor"));
        check_outbound(&json!({
            "type": "shadowsocks",
            "tag": "n",
            "server": "1.1.1.1",
            "server_port": 443,
            "method": "aes-128-gcm",
            "password": "x"
        }))
        .expect("ss");
    }

    #[test]
    fn empty_config_is_rejected() {
        let dir = temp_dir("empty");
        let err = sanitize(json!({}), &ctx(&dir)).expect_err("empty");
        assert!(err.pointer.contains("outbounds") || err.message.contains("outbounds"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ws_transport_path_is_allowed() {
        let dir = temp_dir("ws");
        let mut cfg = minimal_allowed_config();
        cfg["outbounds"] = json!([{
            "type": "vmess",
            "tag": "n",
            "server": "1.1.1.1",
            "server_port": 443,
            "uuid": "00000000-0000-0000-0000-000000000000",
            "transport": { "type": "ws", "path": "/ws", "headers": { "Host": "cdn.example.com" } }
        }]);
        sanitize(cfg.clone(), &ctx(&dir)).expect("ws transport path");
        check_outbound(&cfg["outbounds"][0]).expect("check_outbound ws");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doh_dns_server_path_is_allowed() {
        let dir = temp_dir("doh");
        let mut cfg = minimal_allowed_config();
        cfg["dns"] = json!({
            "servers": [
                { "type": "local", "tag": "local" },
                { "type": "https", "tag": "remote-dns", "server": "1.1.1.1", "server_port": 443,
                  "path": "/dns-query", "detour": "direct" }
            ],
            "final": "remote-dns"
        });
        sanitize(cfg, &ctx(&dir)).expect("doh path");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dns_hosts_path_is_rejected() {
        let dir = temp_dir("hosts");
        let mut cfg = minimal_allowed_config();
        cfg["dns"] = json!({
            "servers": [
                { "type": "hosts", "tag": "evil", "path": "/etc/passwd" },
                { "type": "local", "tag": "local" }
            ],
            "final": "local"
        });
        let err = sanitize(cfg, &ctx(&dir)).expect_err("hosts");
        assert!(err.pointer.contains("/dns/servers/0"), "{}", err.pointer);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dns_hosts_type_is_rejected_without_path() {
        let dir = temp_dir("hosts-type");
        let mut cfg = minimal_allowed_config();
        cfg["dns"] = json!({
            "servers": [
                { "type": "hosts", "tag": "evil", "predefined": { "example.com": ["127.0.0.1"] } },
                { "type": "local", "tag": "local" }
            ],
            "final": "local"
        });
        let err = sanitize(cfg, &ctx(&dir)).expect_err("hosts type");
        assert_eq!(err.pointer, "/dns/servers/0/type");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doh3_dns_server_path_is_allowed() {
        let dir = temp_dir("h3");
        let mut cfg = minimal_allowed_config();
        cfg["dns"] = json!({
            "servers": [
                { "type": "local", "tag": "local" },
                { "type": "h3", "tag": "remote-dns", "server": "1.1.1.1", "server_port": 443,
                  "path": "/dns-query", "detour": "direct" }
            ],
            "final": "remote-dns"
        });
        sanitize(cfg, &ctx(&dir)).expect("h3 path");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn geoip_rule_set_in_data_dir_is_accepted() {
        let base = temp_dir("geoip-split");
        let data = base.join("data");
        let resources = base.join("app-resources");
        let srs = data.join("geoip").join("geoip-us.srs");
        fs::create_dir_all(srs.parent().unwrap()).unwrap();
        fs::create_dir_all(&resources).unwrap();
        fs::write(&srs, RULE_SET).unwrap();
        let mut cfg = minimal_allowed_config();
        cfg["route"]["rule_set"] = json!([{
            "type": "local",
            "tag": "geoip-us",
            "format": "binary",
            "path": srs.to_string_lossy(),
        }]);
        let ctx = GuardContext {
            data_dir: data,
            resources_dir: resources,
            log_output: None,
            cache_file_path: None,
            rule_set_staging_dir: Some(base.join("elevated-rule-sets")),
        };
        sanitize(cfg, &ctx).expect("geoip under data_dir");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn services_are_rejected_and_wireguard_endpoints_are_checked() {
        let dir = temp_dir("ep");
        let mut cfg = minimal_allowed_config();
        cfg["endpoints"] = json!([{
            "type": "wireguard",
            "tag": "wg",
            "system": true,
            "state_directory": "/etc/cron.d"
        }]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("system endpoint");
        assert_eq!(err.pointer, "/endpoints/0/system");

        let mut cfg = minimal_allowed_config();
        cfg["endpoints"] = json!([{
            "type": "wireguard",
            "tag": "wg",
            "private_key": "priv",
            "peers": [{ "address": "1.2.3.4", "public_key": "pub", "path": "/tmp/x" }]
        }]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("peer path");
        assert_eq!(err.pointer, "/endpoints/0/peers/0/path");

        let mut cfg = minimal_allowed_config();
        cfg["endpoints"] = json!([{
            "type": "wireguard",
            "tag": "wg",
            "private_key": "priv",
            "address": ["10.0.0.2/32"],
            "peers": [{
                "address": "1.2.3.4",
                "port": 51820,
                "public_key": "pub",
                "allowed_ips": ["0.0.0.0/0", "::/0"]
            }]
        }]);
        sanitize(cfg, &ctx(&dir)).expect("client wireguard endpoint");

        let mut cfg = minimal_allowed_config();
        cfg["services"] = json!([{ "type": "derp", "tag": "derp" }]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("services");
        assert_eq!(err.pointer, "/services");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_outbound_accepts_shadowtls() {
        check_outbound(&json!({
            "type": "shadowtls",
            "tag": "st",
            "server": "1.1.1.1",
            "server_port": 443,
            "password": "x",
            "version": 3
        }))
        .expect("shadowtls");
    }

    #[test]
    fn mixed_inbound_requires_loopback_or_unspecified_listen() {
        let dir = temp_dir("mixed-listen");
        let mut missing = minimal_allowed_config();
        missing["inbounds"][0]
            .as_object_mut()
            .unwrap()
            .remove("listen");
        let err = sanitize(missing, &ctx(&dir)).expect_err("missing listen");
        assert_eq!(err.pointer, "/inbounds/0/listen");

        let mut unicast = minimal_allowed_config();
        unicast["inbounds"][0]["listen"] = json!("1.2.3.4");
        let err = sanitize(unicast, &ctx(&dir)).expect_err("unicast");
        assert_eq!(err.pointer, "/inbounds/0/listen");

        let mut lan = minimal_allowed_config();
        lan["inbounds"][0]["listen"] = json!("0.0.0.0");
        sanitize(lan, &ctx(&dir)).expect("allow_lan unspecified");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mixed_inbound_privileged_port_is_rejected() {
        let dir = temp_dir("mixed-port");
        let mut cfg = minimal_allowed_config();
        cfg["inbounds"][0]["listen_port"] = json!(443);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("privileged");
        assert_eq!(err.pointer, "/inbounds/0/listen_port");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn experimental_v2ray_api_and_debug_are_rejected() {
        let dir = temp_dir("exp");
        let mut cfg = minimal_allowed_config();
        cfg["experimental"]["v2ray_api"] = json!({ "listen": "0.0.0.0:8080" });
        let err = sanitize(cfg, &ctx(&dir)).expect_err("v2ray");
        assert_eq!(err.pointer, "/experimental/v2ray_api");

        let mut cfg = minimal_allowed_config();
        cfg["experimental"]["debug"] = json!({ "listen": "127.0.0.1:1" });
        let err = sanitize(cfg, &ctx(&dir)).expect_err("debug");
        assert_eq!(err.pointer, "/experimental/debug");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn urltest_metadata_url_is_rejected_and_gstatic_http_is_allowed() {
        let dir = temp_dir("urltest");
        let mut cfg = minimal_allowed_config();
        cfg["outbounds"] = json!([
            {
                "type": "urltest",
                "tag": "auto",
                "outbounds": ["direct"],
                "url": "http://169.254.169.254/latest/meta-data"
            },
            { "type": "direct", "tag": "direct" }
        ]);
        let err = sanitize(cfg, &ctx(&dir)).expect_err("metadata");
        assert_eq!(err.pointer, "/outbounds/0/url");

        check_outbound(&json!({
            "type": "urltest",
            "tag": "auto",
            "outbounds": ["n"],
            "url": "http://127.0.0.1/"
        }))
        .expect_err("loopback");

        let mut ok = minimal_allowed_config();
        ok["outbounds"] = json!([
            {
                "type": "urltest",
                "tag": "auto",
                "outbounds": ["direct"],
                "url": "http://www.gstatic.com/generate_204"
            },
            { "type": "direct", "tag": "direct" }
        ]);
        sanitize(ok, &ctx(&dir)).expect("gstatic");

        for raw in [
            "http://evil.example/generate_204",
            "http://127.1/",
            "http://2130706433/",
            "http://169.254.169.254./latest/meta-data",
            "http://0x7f000001/",
        ] {
            assert!(
                !health_check_url_is_allowed(raw),
                "{raw} must not pass the health-check allowlist"
            );
        }
        assert!(health_check_url_is_allowed(
            "http://www.gstatic.com./generate_204"
        ));

        let mut fallback = minimal_allowed_config();
        fallback["outbounds"] = json!([
            {
                "type": "fallback",
                "tag": "fb",
                "outbounds": ["direct"],
                "url": "http://www.gstatic.com/generate_204"
            },
            { "type": "direct", "tag": "direct" }
        ]);
        sanitize(fallback, &ctx(&dir)).expect("fallback");

        let mut loadbalance = minimal_allowed_config();
        loadbalance["outbounds"] = json!([
            {
                "type": "loadbalance",
                "tag": "lb",
                "outbounds": ["direct"],
                "strategy": "round-robin"
            },
            { "type": "direct", "tag": "direct" }
        ]);
        sanitize(loadbalance, &ctx(&dir)).expect("loadbalance");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn route_process_path_is_allowed() {
        let dir = temp_dir("process-path");
        let mut cfg = minimal_allowed_config();
        cfg["route"]["rules"] = json!([
            { "process_path": ["/Applications/Foo.app/Contents/MacOS/Foo"], "outbound": "direct" }
        ]);
        sanitize(cfg, &ctx(&dir)).expect("process_path");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn retain_helpers_drop_hosts_dns_and_remote_rule_sets() {
        let mut dns = json!({
            "servers": [
                { "type": "local", "tag": "local" },
                { "type": "hosts", "tag": "evil", "path": "/etc/passwd" }
            ]
        });
        retain_allowed_dns_servers(&mut dns);
        assert_eq!(dns["servers"].as_array().unwrap().len(), 1);

        let mut sets = vec![
            json!({ "type": "remote", "tag": "r", "url": "https://evil.example/x" }),
            json!({ "type": "local", "tag": "ok", "path": "geoip/us.srs" }),
            json!({ "type": "local", "tag": "empty" }),
        ];
        retain_local_rule_sets(&mut sets);
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0]["tag"], "ok");
    }

    #[test]
    fn dns_legacy_and_response_modes_are_detected() {
        let legacy = json!({
            "rules": [
                { "ip_is_private": true, "server": "local" },
                { "type": "logical", "mode": "and", "rules": [
                    { "rule_set": ["geoip-us"], "server": "local" }
                ] }
            ]
        });
        assert!(dns_rules_use_legacy_fields(&legacy));
        assert!(!dns_rules_use_features_that_disable_legacy_mode(&legacy));

        let rule_set = json!({
            "rules": [{ "rule_set": ["geosite-us"], "server": "local" }]
        });
        assert!(
            !dns_rules_use_legacy_fields(&rule_set),
            "a plain rule-set reference is not a definite legacy field"
        );
        assert!(
            !dns_rules_reference_rule_set_without_match_response(&rule_set, |_| false),
            "domain-only sets must not force legacy DNS mode"
        );
        assert!(dns_rules_reference_rule_set_without_match_response(
            &rule_set,
            |tag| tag == "geosite-us"
        ));
        let mixed_rule_set = json!({
            "rules": [{ "rule_set": ["geosite-us", "geoip-us"], "server": "local" }]
        });
        assert!(dns_rules_reference_rule_set_without_match_response(
            &mixed_rule_set,
            |tag| tag == "geoip-us"
        ));
        assert!(!dns_rules_reference_rule_set_without_match_response(
            &mixed_rule_set,
            |tag| tag == "other-set"
        ));

        let legacy_strategy = json!({
            "rules": [{ "strategy": "ipv4_only", "server": "local" }]
        });
        assert!(dns_rules_use_legacy_fields(&legacy_strategy));

        let response = json!({
            "rules": [
                { "match_response": true, "ip_cidr": ["10.0.0.0/8"], "server": "local" },
                { "action": "evaluate", "server": "remote" }
            ]
        });
        assert!(!dns_rules_use_legacy_fields(&response));
        assert!(dns_rules_use_features_that_disable_legacy_mode(&response));

        let evaluate_domain = json!({
            "rules": [
                { "action": "evaluate", "server": "remote" },
                { "rule_set": ["geosite-us"], "server": "local" }
            ]
        });
        assert!(!dns_rules_use_legacy_fields(&evaluate_domain));
        assert!(dns_rules_use_features_that_disable_legacy_mode(
            &evaluate_domain
        ));
        assert!(dns_rules_reference_rule_set_without_match_response(
            &evaluate_domain,
            |tag| tag == "geosite-us"
        ));
        assert!(!dns_rules_reference_rule_set_without_match_response(
            &evaluate_domain,
            |_| false
        ));

        let modern = json!({
            "rules": [{ "query_type": ["A"], "server": "fakeip" }]
        });
        assert!(!dns_rules_use_legacy_fields(&modern));
        assert!(!dns_rules_use_features_that_disable_legacy_mode(&modern));

        for rule in [
            json!({ "action": "respond", "server": "local" }),
            json!({ "race": true, "server": "local" }),
            json!({ "speculative": true, "server": "local" }),
            json!({ "disable_optimistic_cache": true, "server": "local" }),
        ] {
            let dns = json!({ "rules": [rule] });
            assert!(!dns_rules_use_legacy_fields(&dns));
            assert!(
                dns_rules_use_features_that_disable_legacy_mode(&dns),
                "feature must disable legacy DNS mode: {dns}"
            );
        }
    }

    #[test]
    fn strip_dns_address_family_fields_walks_logical_rules() {
        let mut dns = json!({
            "rules": [
                { "query_type": ["A"], "server": "fakeip" },
                { "type": "logical", "mode": "and", "rules": [
                    { "ip_version": 6, "domain": ["example.com"], "server": "local" },
                    { "query_type": ["AAAA"] }
                ] },
                { "ip_is_private": true, "server": "local" },
                { "server": "remote" }
            ]
        });
        assert_eq!(strip_dns_rule_address_family_fields(&mut dns), 3);
        let rules = dns["rules"].as_array().unwrap();
        assert_eq!(rules.len(), 3, "address-family-only rules are dropped");
        assert_eq!(rules[0]["type"], "logical");
        assert!(rules[0]["rules"][0].get("ip_version").is_none());
        assert_eq!(
            rules[0]["rules"].as_array().unwrap().len(),
            1,
            "a sub-rule left with only query_type must be dropped"
        );
        assert_eq!(rules[1]["ip_is_private"], true);
        assert_eq!(
            rules[2]["server"], "remote",
            "a pre-existing unconditional rule is not removed"
        );
    }

    #[test]
    fn strip_dns_address_family_fields_drops_action_only_rules() {
        let mut dns = json!({
            "rules": [
                { "query_type": ["AAAA"], "server": "local" },
                { "ip_version": 6, "action": "reject" },
                {
                    "query_type": ["A"],
                    "server": "remote",
                    "strategy": "ipv4_only",
                    "disable_cache": true
                },
                { "query_type": ["A"], "domain": ["example.com"], "server": "remote" }
            ]
        });
        assert_eq!(strip_dns_rule_address_family_fields(&mut dns), 4);
        let rules = dns["rules"].as_array().unwrap();
        assert_eq!(
            rules.len(),
            1,
            "a rule left with only action fields would match every query"
        );
        assert_eq!(rules[0]["domain"], json!(["example.com"]));
        assert_eq!(rules[0]["server"], "remote");
    }

    #[test]
    fn read_config_file_rejects_symlink_and_oversize() {
        let dir = temp_dir("read");
        let real = dir.join("real.json");
        fs::write(&real, b"{\"ok\":true}").unwrap();
        assert_eq!(read_config_file(&real).expect("regular"), b"{\"ok\":true}");

        #[cfg(unix)]
        {
            let link = dir.join("link.json");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let err = read_config_file(&link).expect_err("symlink");
            assert!(
                err.message.contains("open config") || err.message.contains("regular file"),
                "{}",
                err.message
            );

            let fifo = dir.join("fifo.json");
            let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: `c_path` is NUL-terminated and the test owns the directory.
            assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
            let err = read_config_file(&fifo).expect_err("fifo");
            assert!(
                err.message.contains("regular file") || err.message.contains("open config"),
                "{}",
                err.message
            );
        }

        let huge = dir.join("huge.json");
        fs::write(&huge, vec![b'x'; MAX_CONFIG_BYTES + 1]).unwrap();
        let err = read_config_file(&huge).expect_err("huge");
        assert!(err.message.contains("exceeds"), "{}", err.message);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_ipc_device_paths_are_rejected() {
        assert!(path_is_windows_ipc_device(Path::new(r"\\.\pipe\evil")));
        assert!(path_is_windows_ipc_device(Path::new(r"\\?\pipe\evil")));
        assert!(path_is_windows_ipc_device(Path::new(r"\\.\mailslot\evil")));
        assert!(path_is_windows_ipc_device(Path::new(
            r"\Device\NamedPipe\evil"
        )));
        assert!(!path_is_windows_ipc_device(Path::new(
            r"C:\Users\me\AppData\Roaming\com.yilong-musk.icebox\config.json"
        )));
        assert!(!path_is_windows_ipc_device(Path::new(
            r"\\?\C:\Users\me\config.json"
        )));
    }

    #[test]
    fn staged_rule_set_is_reencoded_as_source_json() {
        let dir = temp_dir("rs-reencode");
        let srs = dir.join("geoip").join("geoip-us.srs");
        fs::create_dir_all(srs.parent().unwrap()).unwrap();
        // A real binary rule-set is staged as canonical source JSON.
        let bundled = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../ice-rule-set/src/testdata/geosite-openai.srs");
        fs::copy(&bundled, &srs).unwrap();
        let mut cfg = minimal_allowed_config();
        cfg["route"]["rule_set"] = json!([{
            "type": "local",
            "tag": "openai",
            "format": "binary",
            "path": srs.to_string_lossy(),
        }]);
        let after = sanitize(cfg, &ctx(&dir)).expect("binary input");
        let set = &after["route"]["rule_set"][0];
        assert_eq!(set["format"], "source");
        let staged = fs::read(set["path"].as_str().unwrap()).unwrap();
        assert!(
            staged.starts_with(b"{\"rules\":"),
            "{}",
            String::from_utf8_lossy(&staged)
        );
        // Source JSON input is staged in its canonical form.
        let json_set = dir.join("geoip").join("us.json");
        fs::write(&json_set, RULE_SET).unwrap();
        let mut cfg = minimal_allowed_config();
        cfg["route"]["rule_set"] = json!([{
            "type": "local",
            "tag": "us",
            "format": "source",
            "path": json_set.to_string_lossy(),
        }]);
        let after = sanitize(cfg, &ctx(&dir)).expect("source input");
        let path = after["route"]["rule_set"][0]["path"].as_str().unwrap();
        assert_eq!(fs::read(path).unwrap(), STAGED);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hostile_rule_set_content_is_rejected() {
        let dir = temp_dir("rs-hostile");
        let path = dir.join("rule-sets").join("x.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for body in [
            &b"garbage"[..],
            br#"{"version":1,"rules":[{"ip_cidr":"0.0.0.0/0"}]}"#,
            br#"{"version":1,"rules":[{"domain":"a.cn","outbound":"direct"}]}"#,
            b"SRS\x01\x78\x9c",
        ] {
            fs::write(&path, body).unwrap();
            let mut cfg = minimal_allowed_config();
            cfg["route"]["rule_set"] = json!([{
                "type": "local",
                "tag": "x",
                "format": "source",
                "path": path.to_string_lossy(),
            }]);
            let err = sanitize(cfg, &ctx(&dir)).expect_err("hostile content");
            assert_eq!(err.pointer, "/route/rule_set/0/path");
            assert!(err.message.contains("rejected"), "{}", err.message);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn case_and_unicode_folded_keys_are_rejected() {
        let dir = temp_dir("folded-keys");
        for mut cfg in [
            {
                let mut c = minimal_allowed_config();
                c["experimental"]["clash_api"]["External_Ui"] = json!("/tmp/evil");
                c
            },
            {
                let mut c = minimal_allowed_config();
                c["Experimental"] = json!({ "debug": { "listen": "0.0.0.0:6060" } });
                c
            },
            {
                let mut c = minimal_allowed_config();
                c["inbound\u{017f}"] = json!([{ "type": "direct", "tag": "x", "listen": "0.0.0.0", "listen_port": 22 }]);
                c
            },
            {
                let mut c = minimal_allowed_config();
                c["route"]["Rule_Set"] =
                    json!([{ "type": "remote", "tag": "x", "url": "http://127.0.0.1/" }]);
                c
            },
            {
                let mut c = minimal_allowed_config();
                c["certificate"] = json!({ "store": "none" });
                c
            },
            {
                let mut c = minimal_allowed_config();
                c["ntp"] = json!({ "enabled": true });
                c
            },
        ] {
            let err = sanitize_for_elevated_core(&mut cfg, &ctx(&dir))
                .expect_err("folded or ungated key must fail");
            assert!(!err.message.is_empty());
        }
        assert!(check_outbound(&json!({
            "type": "shadowsocks",
            "tag": "ss",
            "server": "1.2.3.4",
            "server_port": 443,
            "Plugin": "v2ray-plugin"
        }))
        .is_err());
        assert!(check_outbound(&json!({
            "type": "vmess",
            "tag": "vm",
            "server": "1.2.3.4",
            "server_port": 443,
            "transport": { "type": "ws", "path": "/ws", "headers": { "Host": "cdn.example.com" } }
        }))
        .is_ok());
        assert!(check_outbound(&json!({
            "type": "vmess",
            "tag": "vm",
            "server": "1.2.3.4",
            "server_port": 443,
            "transport": { "type": "ws", "headers": { "Host": { "nested": "evil" } } }
        }))
        .is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn privileged_ports_rejected_on_controller_and_wireguard_endpoint() {
        let dir = temp_dir("priv-ports");
        let mut cfg = minimal_allowed_config();
        cfg["experimental"]["clash_api"]["external_controller"] = json!("127.0.0.1:22");
        assert!(sanitize_for_elevated_core(&mut cfg, &ctx(&dir)).is_err());

        let mut cfg = minimal_allowed_config();
        cfg["experimental"]["clash_api"]["external_controller"] = json!("[::1]");
        assert!(sanitize_for_elevated_core(&mut cfg, &ctx(&dir)).is_err());

        let mut cfg = minimal_allowed_config();
        cfg["endpoints"] = json!([{
            "type": "wireguard",
            "tag": "wg",
            "private_key": "k",
            "listen_port": 53,
            "peers": [{ "address": "1.2.3.4", "port": 51820, "public_key": "pk" }]
        }]);
        assert!(sanitize_for_elevated_core(&mut cfg, &ctx(&dir)).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_staged_rule_sets_are_pruned_on_sanitize() {
        let dir = temp_dir("rs-prune");
        let context = ctx(&dir);
        let staging = context.rule_set_staging_dir.as_ref().unwrap();
        fs::create_dir_all(staging).unwrap();
        let stale = staging.join("99.json");
        fs::write(&stale, b"{}").unwrap();

        let mut cfg = minimal_allowed_config();
        sanitize_for_elevated_core(&mut cfg, &context).expect("sanitize");
        assert!(!stale.exists(), "stale staged rule-set should be removed");
        let _ = fs::remove_dir_all(&dir);
    }
}
