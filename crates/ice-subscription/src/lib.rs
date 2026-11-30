// SPDX-License-Identifier: GPL-3.0-or-later

//! Subscription CRUD, format detection, normalization, fetch, store, merge.
//!
//! Format priority: sing-box JSON first, then Clash-compatible YAML/text (slice 6).

mod clash;
mod decode;
mod error;
mod fetch;
mod info_labels;
mod limits;
mod merge;
mod prune;
mod reserved;
mod rule_set_download;
mod share;
mod store;
mod tls_fetch;
mod uri;
mod url;
mod userinfo;

/// Upper bound for simultaneous subscription network fetches.
pub(crate) const MAX_FETCH_CONCURRENCY: usize = 8;

mod manager;
#[cfg(test)]
mod tests_g5;

pub use clash::{
    normalize_dns_on, parse_clash_profile, parse_clash_with_stats, ClashParseResult,
    CLASH_SUPPORTED_TYPES, MAX_CLASH_PROXIES,
};
pub use decode::maybe_decode_base64;
pub use error::SubscriptionError;
pub use fetch::{
    download_direct, DefaultFetcher, DirectFetcher, FetchBytes, FetchClient, FetchResponse,
    HttpFetcher, MockFetchMode, MockFetcher, PanicOnceMode, SubscriptionProxy, FETCH_TIMEOUT,
    FETCH_TOTAL_TIMEOUT, MAX_BODY_BYTES,
};
pub use info_labels::{classify_provider_lines, ClassifiedProviderLine, ProviderInfoRole};
pub use manager::{FetchedAdd, FetchedUpdate, MemorySubscriptionManager, SubscriptionManager};
pub use merge::{
    active_subscription, drop_ineffective_rules, list_profile_outbounds, load_active_profile,
    resolve_selected_tag, short_id, ProfileCache,
};
pub use rule_set_download::{
    prune_rule_set_cache, read_rule_set_cache_meta, refresh_rule_sets, rule_set_statuses,
    RuleSetCacheMeta, RuleSetRefresh, RuleSetRefreshMode, RuleSetRefreshReport, RuleSetStatus,
    RULE_SET_CACHE_MAX_IDLE,
};
pub use share::{subscription_share_text, SubscriptionShareKind};
pub use store::{
    apply_error_to_index, apply_success_to_index, clear_error_in_index, clear_subscription_error,
    commit_subscription_success, load_index, mark_refreshed_in_index, mark_subscription_refreshed,
    read_index, read_nodes, read_profile, recover_subscription_dirs, remove_subscription,
    save_index, set_active, set_auto_update, set_enabled, write_subscription_error,
    write_subscription_success, SubscriptionPaths,
};
pub use tls_fetch::{TlsDialError, TlsSession};
pub use uri::{looks_like_uri_list, parse_uri_list_profile, MAX_URI_LINES};
pub use url::{
    redact_subscription_url_for_log, redact_subscription_url_for_ui, redact_urls_in_text,
};
pub use userinfo::{parse_userinfo_header, provider_info_lines, SubscriptionUserInfo};

use ice_config::{
    HostPlatform, NormalizedOutbound, NormalizedProfile, NormalizedRoute, ProfileParseStats,
    UiMessage,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::decode::maybe_decode_base64 as decode_body;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionFormat {
    SingBox,
    Clash,
    /// Proxy share-link list (`vless://`, `trojan://`, `hysteria2://`, ...).
    UriList,
    Unknown,
}

/// Where a subscription body came from. File imports have no remote URL and
/// are left out of network refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionSource {
    #[default]
    Remote,
    File,
}

/// Refresh cadence offered for per-subscription auto-update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoUpdateInterval {
    OneHour,
    ThreeHours,
    SixHours,
    TwelveHours,
    TwentyFourHours,
}

impl AutoUpdateInterval {
    pub const ALL: [AutoUpdateInterval; 5] = [
        AutoUpdateInterval::OneHour,
        AutoUpdateInterval::ThreeHours,
        AutoUpdateInterval::SixHours,
        AutoUpdateInterval::TwelveHours,
        AutoUpdateInterval::TwentyFourHours,
    ];

    pub fn hours(self) -> u32 {
        match self {
            AutoUpdateInterval::OneHour => 1,
            AutoUpdateInterval::ThreeHours => 3,
            AutoUpdateInterval::SixHours => 6,
            AutoUpdateInterval::TwelveHours => 12,
            AutoUpdateInterval::TwentyFourHours => 24,
        }
    }

    pub fn duration(self) -> std::time::Duration {
        std::time::Duration::from_secs(self.hours() as u64 * 3600)
    }

    /// Used when a subscription predates interval selection (auto_update on,
    /// no interval stored): the closest cadence to the original 30-minute tick.
    pub fn default_duration() -> std::time::Duration {
        AutoUpdateInterval::OneHour.duration()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubscriptionMeta {
    pub id: Uuid,
    pub name: String,
    pub url: String,
    #[serde(default, alias = "enabled")]
    pub active: bool,
    pub format: SubscriptionFormat,
    pub node_count: usize,
    #[serde(default)]
    pub group_count: usize,
    #[serde(default)]
    pub rule_count: usize,
    #[serde(default)]
    pub has_dns: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parse_warnings: Vec<UiMessage>,
    /// RFC 3339 timestamp on disk; the stored JSON shape is unchanged.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub last_updated: Option<OffsetDateTime>,
    pub last_error: Option<UiMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    /// Client whose response `etag` / `last_modified` were issued for; they
    /// are sent only on that client's request. `None` on subscriptions saved
    /// before the sing-box client existed, which were always fetched as
    /// [`FetchClient::Generic`], and on file imports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_as: Option<FetchClient>,
    /// Provider traffic counters (`subscription-userinfo` header) as of the
    /// last successful fetch; `None` when the provider never sent any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub userinfo: Option<SubscriptionUserInfo>,
    /// Usage / expiry entries the provider embeds in the proxy list
    /// (`Traffic: 10 GB | 100 GB`, `剩余流量：99 GB`, or the same
    /// phrase in any of the 16 supported languages), verbatim and in
    /// list order. Empty when the subscription carries no such entries.
    /// The matching proxies are omitted from the node list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_info: Vec<String>,
    /// Refresh this subscription on a background schedule when enabled.
    #[serde(default)]
    pub auto_update: bool,
    /// Cadence for the background refresh; `None` falls back to
    /// [`AutoUpdateInterval::default_duration`] for legacy entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_update_interval: Option<AutoUpdateInterval>,
    /// Missing on subscriptions saved before file import existed.
    #[serde(default)]
    pub source: SubscriptionSource,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SubscriptionIndex {
    pub items: Vec<SubscriptionMeta>,
}

pub fn detect_format(raw: &str) -> SubscriptionFormat {
    let trimmed = raw.trim_start();
    // HTML error pages sometimes contain the substring `proxies:` and used to
    // be classified as Clash, then panic inside the YAML parser.
    if looks_like_markup(trimmed) {
        return SubscriptionFormat::Unknown;
    }
    // Cheap structural sniff instead of a full JSON parse (bodies can be up to
    // 8 MiB): sing-box bodies are objects carrying a quoted `outbounds` /
    // `endpoints` key. The real parse happens later in `parse_singbox_profile`,
    // so a classification here loses no information or error detail.
    if trimmed.starts_with('{')
        && (trimmed.contains("\"outbounds\"") || trimmed.contains("\"endpoints\""))
    {
        return SubscriptionFormat::SingBox;
    }

    // Zero-allocation case-insensitive scan (no `to_ascii_lowercase` copy).
    if crate::decode::contains_ascii_case_insensitive(trimmed, "proxies:")
        || crate::decode::contains_ascii_case_insensitive(trimmed, "proxy-groups:")
        || crate::decode::contains_ascii_case_insensitive(trimmed, "mixed-port:")
    {
        return SubscriptionFormat::Clash;
    }

    if uri::looks_like_uri_list(trimmed) {
        return SubscriptionFormat::UriList;
    }

    SubscriptionFormat::Unknown
}

/// Parse raw content into normalized sing-box outbounds.
pub fn parse_subscription(
    raw: &str,
    format: SubscriptionFormat,
) -> Result<Vec<NormalizedOutbound>, SubscriptionError> {
    match format {
        SubscriptionFormat::SingBox => parse_singbox(raw),
        SubscriptionFormat::Clash => parse_clash(raw),
        SubscriptionFormat::UriList => uri::parse_uri_list_profile(raw).map(|p| p.nodes),
        SubscriptionFormat::Unknown => {
            let detected = detect_format(raw);
            match detected {
                SubscriptionFormat::Unknown => Err(SubscriptionError::UnknownFormat),
                other => parse_subscription(raw, other),
            }
        }
    }
}

/// Format of a raw body after base64 decoding, without parsing it.
pub(crate) fn sniff_format(raw: &str) -> SubscriptionFormat {
    decode_body(raw).map_or(SubscriptionFormat::Unknown, |decoded| {
        detect_format(&decoded)
    })
}

/// Whether parsing dropped route rules that reference rule sets ice-box
/// cannot load (plain-`http` or otherwise unusable). The warning is persisted with the profile, so this also
/// holds for a profile read back from disk.
pub(crate) fn lost_rule_set_rules(warnings: &[UiMessage]) -> bool {
    warnings
        .iter()
        .any(|w| w.key == "parse.routeRuleSetMissing")
}

/// Decode optional base64 wrapper, detect format, parse full profile.
pub fn normalize_raw_body(
    raw: &str,
    platform: HostPlatform,
) -> Result<(SubscriptionFormat, NormalizedProfile), SubscriptionError> {
    let decoded = decode_body(raw)?;
    let format = detect_format(&decoded);
    if format == SubscriptionFormat::Unknown {
        return Err(SubscriptionError::UnknownFormat);
    }
    let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        parse_profile(&decoded, format, platform)
    }));
    match parsed {
        Ok(result) => result.map(|profile| (format, profile)),
        Err(payload) => Err(SubscriptionError::ParseFailed(format!(
            "parser panicked: {}",
            panic_payload_message(payload.as_ref())
        ))),
    }
}

fn looks_like_markup(trimmed: &str) -> bool {
    const MARKERS: &[&str] = &["<!doctype", "<html", "<head", "<body", "<?xml"];
    MARKERS.iter().any(|marker| {
        trimmed.len() >= marker.len()
            && trimmed.as_bytes()[..marker.len()].eq_ignore_ascii_case(marker.as_bytes())
    })
}

pub(crate) fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

pub fn parse_profile(
    raw: &str,
    format: SubscriptionFormat,
    platform: HostPlatform,
) -> Result<NormalizedProfile, SubscriptionError> {
    match format {
        SubscriptionFormat::SingBox => parse_singbox_profile(raw),
        SubscriptionFormat::Clash => parse_clash_profile(raw, platform),
        SubscriptionFormat::UriList => uri::parse_uri_list_profile(raw),
        SubscriptionFormat::Unknown => {
            let detected = detect_format(raw);
            match detected {
                SubscriptionFormat::Unknown => Err(SubscriptionError::UnknownFormat),
                other => parse_profile(raw, other, platform),
            }
        }
    }
}

/// Identity, validators and update policy for a profile that is already
/// parsed; [`meta_from_profile`] fills the profile-derived counters.
pub(crate) struct MetaSeed {
    pub id: Uuid,
    pub name: String,
    pub url: String,
    pub format: SubscriptionFormat,
    pub active: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub auto_update: bool,
    pub auto_update_interval: Option<AutoUpdateInterval>,
}

pub(crate) fn meta_from_profile(
    seed: MetaSeed,
    profile: &mut NormalizedProfile,
) -> SubscriptionMeta {
    let MetaSeed {
        id,
        name,
        url,
        format,
        active,
        etag,
        last_modified,
        auto_update,
        auto_update_interval,
    } = seed;
    let provider_info = userinfo::detach_provider_info_nodes(profile);
    SubscriptionMeta {
        id,
        name,
        url,
        active,
        format,
        node_count: profile.nodes.len(),
        group_count: profile.groups.len(),
        // Same count the Rules page shows: loading drops the rules that can
        // never take effect (`merge::drop_ineffective_rules`).
        rule_count: profile
            .route
            .rules
            .iter()
            .filter(|rule| !ice_config::rule_never_takes_effect(rule))
            .count(),
        has_dns: profile.dns.is_some(),
        parse_warnings: profile.parse_stats.warnings.clone(),
        last_updated: Some(OffsetDateTime::now_utc()),
        last_error: None,
        etag,
        last_modified,
        fetched_as: None,
        userinfo: None,
        provider_info,
        auto_update,
        auto_update_interval,
        source: SubscriptionSource::Remote,
    }
}

pub(crate) fn meta_from_fetched_profile(
    current: &SubscriptionMeta,
    fetched: &FetchResponse,
    fetched_as: FetchClient,
    format: SubscriptionFormat,
    profile: &mut NormalizedProfile,
) -> SubscriptionMeta {
    // Cached validators carry over only while the same client answers: one
    // issued for the other client's body must never be sent with this one.
    let same_client = current.fetched_as.unwrap_or(FetchClient::Generic) == fetched_as;
    let mut meta = meta_from_profile(
        MetaSeed {
            id: current.id,
            name: current.name.clone(),
            url: current.url.clone(),
            format,
            active: current.active,
            etag: fetched
                .etag
                .clone()
                .or_else(|| current.etag.clone().filter(|_| same_client)),
            last_modified: fetched
                .last_modified
                .clone()
                .or_else(|| current.last_modified.clone().filter(|_| same_client)),
            auto_update: current.auto_update,
            auto_update_interval: current.auto_update_interval,
        },
        profile,
    );
    meta.fetched_as = Some(fetched_as);
    // A successful fetch that omits the header keeps the last counters the
    // provider reported; a conditional (304) response may still refresh them.
    meta.userinfo = fetched.userinfo.or(current.userinfo);
    meta.source = current.source;
    meta
}

pub fn parse_singbox_profile(raw: &str) -> Result<NormalizedProfile, SubscriptionError> {
    let value: serde_json::Value = serde_json::from_str(raw)
        .map_err(|e| SubscriptionError::ParseFailed(format!("sing-box json: {e}")))?;

    let mut nodes = Vec::new();
    let mut groups = Vec::new();
    let mut parse_stats = ProfileParseStats::default();

    if let Some(outbounds) = value
        .get("outbounds")
        .or_else(|| value.get("endpoints"))
        .and_then(|v| v.as_array())
    {
        for (idx, item) in outbounds.iter().enumerate() {
            let ty = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let tag = item
                .get("tag")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("outbound-{idx}"));
            if let Err(err) = ice_config_guard::check_outbound(item) {
                let is_group = matches!(
                    ty,
                    "selector" | "urltest" | "fallback" | "loadbalance" | "load-balance"
                );
                if is_group {
                    parse_stats.skipped_groups += 1;
                } else {
                    parse_stats.skipped_proxies += 1;
                }
                parse_stats.warnings.push(
                    UiMessage::new("parse.skippedOutbound")
                        .with("tag", tag)
                        .with("detail", err.to_string()),
                );
                continue;
            }
            let entry = NormalizedOutbound {
                tag: tag.clone(),
                outbound: std::sync::Arc::new(item.clone()),
            };
            match ty {
                "selector" | "urltest" | "fallback" | "loadbalance" | "load-balance" => {
                    groups.push(entry);
                }
                "direct" | "block" | "dns" => {}
                _ => nodes.push(entry),
            }
        }
    }

    if nodes.is_empty() {
        return Err(SubscriptionError::EmptyNodes);
    }

    let limits = crate::limits::Limits::default();
    if nodes.len() > limits.max_nodes {
        let dropped = nodes.len() - limits.max_nodes;
        nodes.truncate(limits.max_nodes);
        parse_stats
            .warnings
            .push(crate::limits::Limits::warning("nodes", dropped));
    }
    if groups.len() > limits.max_groups {
        let dropped = groups.len() - limits.max_groups;
        groups.truncate(limits.max_groups);
        parse_stats
            .warnings
            .push(crate::limits::Limits::warning("groups", dropped));
    }

    let default_outbound = groups.first().map(|g| g.tag.clone());

    let route = if let Some(r) = value.get("route") {
        let mut rules = r
            .get("rules")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if rules.len() > limits.max_rules {
            let dropped = rules.len() - limits.max_rules;
            rules.truncate(limits.max_rules);
            parse_stats
                .warnings
                .push(crate::limits::Limits::warning("rules", dropped));
        }
        NormalizedRoute {
            rules,
            // sing-box routes unmatched traffic to the first outbound when
            // `final` is unset; panels rely on that (their first outbound is
            // the main selector). A tag the parser dropped falls back in
            // `prune_dangling_refs`.
            final_outbound: r
                .get("final")
                .and_then(|v| v.as_str())
                .or_else(|| first_outbound_tag(&value))
                .unwrap_or("direct")
                .to_string(),
            rule_sets: provider_rule_sets(r.get("rule_set")),
        }
    } else {
        NormalizedRoute {
            final_outbound: groups
                .first()
                .map(|g| g.tag.clone())
                .unwrap_or_else(|| "proxy".into()),
            ..Default::default()
        }
    };

    Ok({
        let mut profile = NormalizedProfile {
            nodes,
            groups,
            route,
            dns: value.get("dns").cloned().and_then(provider_dns),
            default_outbound,
            parse_stats,
        };
        crate::reserved::rename_reserved_tags(&mut profile);
        crate::prune::prune_dangling_refs(&mut profile);
        profile
    })
}

fn first_outbound_tag(value: &serde_json::Value) -> Option<&str> {
    value
        .get("outbounds")?
        .as_array()?
        .first()?
        .get("tag")?
        .as_str()
}

/// The provider's rule-sets ice-box can load: local sets, and remote sets
/// rewritten to a `download` marker (fetched and sanitized by the app, with
/// a bundled fallback when the URL is a copy of a bundled file). The core
/// never fetches a set itself. Other sets are dropped; rules that reference
/// them are pruned with a warning.
fn provider_rule_sets(raw: Option<&serde_json::Value>) -> Vec<serde_json::Value> {
    let Some(sets) = raw.and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    let mut downloads = Vec::new();
    let mut other = Vec::new();
    for set in sets {
        match ice_config::download_marker_for_remote(set) {
            Some(marker) => downloads.push(marker),
            None => other.push(set.clone()),
        }
    }
    ice_config_guard::retain_local_rule_sets(&mut other);
    other.extend(downloads);
    other
}

/// The provider's DNS block with disallowed servers removed, or `None` when
/// no server is left. A block without servers cannot resolve anything; `None`
/// lets the built-in DNS apply instead. Panels still emitting the legacy
/// server format (`address` without `type`) end up here.
fn provider_dns(mut dns: serde_json::Value) -> Option<serde_json::Value> {
    ice_config_guard::retain_allowed_dns_servers(&mut dns);
    (dns_server_count(&dns) > 0).then_some(dns)
}

fn dns_server_count(dns: &serde_json::Value) -> usize {
    dns.get("servers")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len)
}

pub fn parse_singbox(raw: &str) -> Result<Vec<NormalizedOutbound>, SubscriptionError> {
    Ok(parse_singbox_profile(raw)?.nodes)
}

fn parse_clash(raw: &str) -> Result<Vec<NormalizedOutbound>, SubscriptionError> {
    Ok(parse_clash_profile(raw, HostPlatform::MacOs)?.nodes)
}

fn name_from_disposition(cd: Option<&str>) -> Option<String> {
    let cd = cd?;
    // filename="foo.json" or filename=foo.json
    for part in cd.split(';') {
        let part = part.trim();
        if let Some(rest) = part
            .strip_prefix("filename=")
            .or_else(|| part.strip_prefix("filename*="))
        {
            let name = rest.trim().trim_matches('"');
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn name_from_url(url: &str) -> Option<String> {
    let path = url.split('?').next().unwrap_or(url);
    let seg = path.rsplit('/').next().unwrap_or("");
    if seg.is_empty() || seg == path {
        return None;
    }
    Some(seg.to_string())
}

pub fn resolve_subscription_name(
    user_name: Option<&str>,
    content_disposition: Option<&str>,
    url: &str,
    id: Uuid,
) -> String {
    if let Some(n) = user_name.map(str::trim).filter(|s| !s.is_empty()) {
        return n.to_string();
    }
    if let Some(n) = name_from_disposition(content_disposition) {
        return n;
    }
    if let Some(n) = name_from_url(url) {
        return n;
    }
    format!("Subscription-{}", short_id(&id))
}
