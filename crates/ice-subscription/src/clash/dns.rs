// SPDX-License-Identifier: GPL-3.0-or-later

//! Clash `dns` → sing-box `dns` block.
//!
//! Windows emission differs (`docs/tun.md`): UDP upstreams are dialed by the core's own UDP outbound and
//! captured by its own TUN (always fail); fake-ip answers (198.18.0.0/15)
//! are outside the Windows auto-route sub-ranges and unreachable; and the
//! OS-resolver-backed `local` server re-enters the TUN via the adapter DNS,
//! risking a query loop. The Windows shape therefore forces TCP transports,
//! drops the fakeip server and the `local` server, and rewires every
//! `local` reference to the DNS `final` tag.

use ice_config::{NormalizedProfile, UiMessage};
use serde_json::{json, Value};

/// Platform-selectable DNS builder so the Windows shape is testable on any
/// host.
pub fn parse_dns_on(doc: &Value, windows: bool) -> (Option<Value>, Vec<UiMessage>) {
    let mut warnings = Vec::new();
    let Some(dns) = doc.get("dns") else {
        return (None, warnings);
    };

    let enabled = dns.get("enable").and_then(|v| v.as_bool()).unwrap_or(true);
    if !enabled {
        return (None, warnings);
    }

    let mut servers = Vec::new();
    let mut tag_idx = 0usize;

    if let Some(list) = dns.get("nameserver").and_then(|v| v.as_array()) {
        for entry in list {
            if let Some(s) = entry.as_str() {
                if let Some(server) = map_dns_server(s, &mut tag_idx) {
                    servers.push(server);
                } else {
                    warnings
                        .push(UiMessage::new("parse.dnsUnsupportedNameserver").with("server", s));
                }
            }
        }
    }

    if let Some(list) = dns.get("fallback").and_then(|v| v.as_array()) {
        for entry in list {
            if let Some(s) = entry.as_str() {
                if let Some(server) = map_dns_server(s, &mut tag_idx) {
                    servers.push(server);
                }
            }
        }
    }

    if servers.is_empty() {
        warnings.push(UiMessage::new("parse.dnsNoUsableNameserver"));
        return (None, warnings);
    }

    // Windows TUN: UDP upstreams are captured by the core's own TUN; rewrite
    // them to DoT on the same host so every server is TCP-capable.
    //
    // The shape is persisted with the parsed profile, so it is emitted for
    // every Windows parse. The config builder repairs it for a system-proxy
    // build, which has no TUN peer and must keep the OS resolver reachable.
    if windows {
        for server in &mut servers {
            if server.get("type").and_then(|v| v.as_str()) == Some("udp") {
                if let Some(obj) = server.as_object_mut() {
                    obj.insert("type".into(), json!("tls"));
                    obj.insert("server_port".into(), json!(853));
                }
            }
        }
    }

    // Windows TUN needs an IP-hosted TCP anchor: a domain-hosted server would
    // need a `domain_resolver` for itself, and a chain ending in itself is a
    // circular dependency that aborts the DNS service (`FATAL ... circular
    // server dependency`). Use the last IP-hosted server, else a builtin DoT
    // anchor; `final` and every `domain_resolver` point at it.
    let anchor_tag = if windows {
        let anchor = servers
            .iter()
            .rev()
            .find(|server| {
                server
                    .get("server")
                    .and_then(|v| v.as_str())
                    .is_some_and(|host| host.parse::<std::net::IpAddr>().is_ok())
            })
            .map(|server| {
                server
                    .get("tag")
                    .and_then(|v| v.as_str())
                    .unwrap_or("dns-remote")
                    .to_string()
            })
            .unwrap_or_else(|| {
                let tag = format!("dns-remote-{tag_idx}");
                tag_idx += 1;
                servers.push(builtin_dot_anchor(tag.clone()));
                tag
            });
        Some(anchor)
    } else {
        None
    };

    let final_tag = anchor_tag.unwrap_or_else(|| {
        servers
            .last()
            .and_then(|s| s.get("tag"))
            .and_then(|v| v.as_str())
            .unwrap_or("dns-remote")
            .to_string()
    });

    let mut out = json!({
        "final": final_tag,
        "strategy": if windows { "ipv4_only" } else { "prefer_ipv4" },
    });

    let mut needs_local = servers.iter().any(server_needs_domain_resolver);
    let mut dns_rules: Vec<Value> = Vec::new();

    if !windows && dns.get("ipv6").and_then(|v| v.as_bool()) == Some(false) {
        out["strategy"] = json!("ipv4_only");
    }

    if let Some(range) = dns.get("fake-ip-range").and_then(|v| v.as_str()) {
        if windows {
            // The fake-ip range (198.18.0.0/15) is not captured by the
            // Windows auto-route sub-ranges; fake-ip answers are
            // unreachable (V11). The filter suffixes still resolve via a
            // real server below; the A/AAAA → fakeip rule is dropped.
        } else {
            servers.insert(
                0,
                json!({
                    "type": "fakeip",
                    "tag": "fakeip",
                    "inet4_range": range,
                }),
            );
        }

        if let Some(filters) = dns.get("fake-ip-filter").and_then(|v| v.as_array()) {
            for f in filters {
                if let Some(s) = f.as_str() {
                    if s.starts_with("*.") {
                        needs_local = true;
                        dns_rules.push(json!({
                            "domain_suffix": [s.trim_start_matches("*.")],
                            "server": if windows { final_tag.clone() } else { "local".to_string() },
                        }));
                    } else if s.starts_with('.') {
                        needs_local = true;
                        dns_rules.push(json!({
                            "domain_suffix": [s.trim_start_matches('.')],
                            "server": if windows { final_tag.clone() } else { "local".to_string() },
                        }));
                    }
                }
            }
        }
        if !windows {
            dns_rules.push(json!({
                "query_type": ["A", "AAAA"],
                "server": "fakeip",
            }));
        }
    }

    // Windows: `local` re-enters the TUN via the adapter DNS; point every
    // `domain_resolver` at the `final` tag instead and never emit `local`.
    if windows {
        for server in &mut servers {
            if server.get("domain_resolver").and_then(|v| v.as_str()) == Some("local") {
                if let Some(obj) = server.as_object_mut() {
                    obj.insert("domain_resolver".into(), json!(final_tag.clone()));
                }
            }
        }
    } else if needs_local
        && !servers
            .iter()
            .any(|s| s.get("tag").and_then(|v| v.as_str()) == Some("local"))
    {
        // sing-box 1.12+: nameservers with a domain address must resolve their
        // host via another server (`domain_resolver`) — the `local` (OS
        // resolver) server also backs fake-ip-filter rules.
        servers.insert(0, json!({ "type": "local", "tag": "local" }));
    }

    let obj = out.as_object_mut().expect("out is an object");
    obj.insert("servers".into(), json!(servers));
    if !dns_rules.is_empty() {
        obj.insert("rules".into(), json!(dns_rules));
    }

    // Clash `dns.listen` (LAN DNS server) has no sing-box equivalent (the
    // `dns` inbound type does not exist); it is dropped silently rather than
    // kept.

    (Some(out), warnings)
}

/// Re-apply the platform DNS shape to an already-converted `profile.dns`
/// (sing-box form). No-op off-Windows.
///
/// The desktop caches the parsed profile on disk (`profile.json`) and reuses
/// it across app versions, so a profile parsed by an older binary keeps its
/// old DNS shape (fakeip + `local` + UDP upstreams) even after the Windows
/// emission landed. Loading therefore re-normalizes: drop fakeip / `local`
/// servers and rules, UDP → DoT, pin `final` and every `domain_resolver` to
/// the last IP-hosted TCP server (circular-dependency guard, V12), force
/// `ipv4_only`. Mirrors the Windows branch of [`parse_dns_on`].
pub fn normalize_dns_on(profile: &mut NormalizedProfile, windows: bool) {
    if !windows {
        return;
    }
    let Some(dns) = profile.dns.as_mut() else {
        return;
    };

    // Server phase: drop fakeip / `local`, UDP → DoT, pin the anchor. The
    // block ends the `servers` borrow so `dns` can be mutated below.
    let (anchor, usable, dropped_fakeip_tags, dropped_local_tags) = {
        let Some(servers) = dns.get_mut("servers").and_then(|v| v.as_array_mut()) else {
            return;
        };

        let mut dropped_fakeip_tags: std::collections::HashSet<String> =
            std::collections::HashSet::from(["fakeip".to_string()]);
        let mut dropped_local_tags: std::collections::HashSet<String> =
            std::collections::HashSet::from(["local".to_string()]);
        for server in servers.iter() {
            let Some(tag) = server.get("tag").and_then(|v| v.as_str()) else {
                continue;
            };
            match server.get("type").and_then(|v| v.as_str()) {
                Some("fakeip") => {
                    dropped_fakeip_tags.insert(tag.to_string());
                }
                Some("local") => {
                    dropped_local_tags.insert(tag.to_string());
                }
                _ => {}
            }
        }

        // fakeip answers are unreachable on Windows (V11) and `local`
        // re-enters the TUN via the adapter DNS.
        servers.retain(|s| {
            !matches!(
                s.get("type").and_then(|v| v.as_str()),
                Some("fakeip" | "local")
            )
        });
        for server in servers.iter() {
            if let Some(tag) = server.get("tag").and_then(|v| v.as_str()) {
                dropped_fakeip_tags.remove(tag);
                dropped_local_tags.remove(tag);
            }
        }

        // UDP-based upstreams (`udp`, `quic`, `h3`) are captured or rejected
        // on Windows TUN; rewrite to TCP equivalents (`tls` / `https`).
        for server in servers.iter_mut() {
            let kind = server
                .get("type")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            match kind.as_deref() {
                Some("udp" | "quic") => {
                    if let Some(obj) = server.as_object_mut() {
                        obj.insert("type".into(), json!("tls"));
                        obj.insert("server_port".into(), json!(853));
                        if kind.as_deref() == Some("quic") {
                            if let Some(tls) = obj.get_mut("tls").and_then(Value::as_object_mut) {
                                tls.remove("alpn");
                            }
                        }
                    }
                }
                Some("h3") => {
                    if let Some(obj) = server.as_object_mut() {
                        obj.insert("type".into(), json!("https"));
                        if let Some(tls) = obj.get_mut("tls").and_then(Value::as_object_mut) {
                            tls.remove("alpn");
                        }
                    }
                }
                _ => {}
            }
        }

        // The resolution anchor must be an IP-hosted TCP server; a
        // domain-hosted `final` is a startup FATAL (circular server
        // dependency, V12).
        let anchor = servers
            .iter()
            .rev()
            .find(|server| {
                server
                    .get("server")
                    .and_then(|v| v.as_str())
                    .is_some_and(|host| host.parse::<std::net::IpAddr>().is_ok())
            })
            .map(|server| {
                server
                    .get("tag")
                    .and_then(|v| v.as_str())
                    .unwrap_or("dns-remote")
                    .to_string()
            })
            .unwrap_or_else(|| {
                servers.push(builtin_dot_anchor("dns-remote-anchor".to_string()));
                "dns-remote-anchor".to_string()
            });

        for server in servers.iter_mut() {
            if server
                .get("domain_resolver")
                .and_then(|v| v.as_str())
                .is_some_and(|tag| dropped_local_tags.contains(tag))
            {
                if let Some(obj) = server.as_object_mut() {
                    obj.insert("domain_resolver".into(), json!(anchor.clone()));
                }
            }
        }

        (
            anchor,
            !servers.is_empty(),
            dropped_fakeip_tags,
            dropped_local_tags,
        )
    };

    dns["final"] = json!(anchor);

    fn rewrite_windows_dns_rules(
        rules: Option<&mut Value>,
        dropped_fakeip: &std::collections::HashSet<String>,
        dropped_local: &std::collections::HashSet<String>,
        anchor: &str,
    ) {
        let Some(rules) = rules.and_then(|v| v.as_array_mut()) else {
            return;
        };
        rules.retain_mut(|rule| {
            if rule
                .get("server")
                .and_then(|v| v.as_str())
                .is_some_and(|tag| dropped_fakeip.contains(tag))
            {
                return false;
            }
            if rule
                .get("server")
                .and_then(|v| v.as_str())
                .is_some_and(|tag| dropped_local.contains(tag))
            {
                if let Some(obj) = rule.as_object_mut() {
                    obj.insert("server".into(), json!(anchor));
                }
            }
            rewrite_windows_dns_rules(rule.get_mut("rules"), dropped_fakeip, dropped_local, anchor);
            true
        });
    }

    rewrite_windows_dns_rules(
        dns.get_mut("rules"),
        &dropped_fakeip_tags,
        &dropped_local_tags,
        &anchor,
    );

    // Safe parse-time default. The config builder applies the user's IPv6
    // switches afterwards (system proxy can use prefer_ipv4 / prefer_ipv6;
    // Windows TUN clamps back to ipv4_only, #4178).
    dns["strategy"] = json!("ipv4_only");

    if !usable {
        profile.dns = None;
    }
}

/// Whether a mapped nameserver dials a domain host (needs `domain_resolver`).
fn server_needs_domain_resolver(server: &Value) -> bool {
    let Some(host) = server.get("server").and_then(|v| v.as_str()) else {
        return false;
    };
    host.parse::<std::net::IpAddr>().is_err()
}

/// Placeholder: the builder rewrites `server` and strips
/// [`ice_config::BUILTIN_DOT_ANCHOR_FIELD`].
fn builtin_dot_anchor(tag: String) -> Value {
    let mut server = json!({
        "type": "tls",
        "tag": tag,
        "server": ice_config::FALLBACK_DOT_RESOLVERS[0].address,
        "server_port": 853,
    });
    server[ice_config::BUILTIN_DOT_ANCHOR_FIELD] = json!(true);
    server
}

fn map_dns_server(raw: &str, tag_idx: &mut usize) -> Option<Value> {
    let tag = format!("dns-remote-{tag_idx}");
    *tag_idx += 1;

    let mut server = if raw.starts_with("https://") {
        let host = raw.trim_start_matches("https://").split('/').next()?;
        json!({
            "type": "https",
            "tag": tag,
            "server": host,
            "server_port": 443,
            "path": "/dns-query",
        })
    } else if raw.starts_with("tls://") {
        let host_port = raw.trim_start_matches("tls://");
        let (host, port) = host_port.rsplit_once(':').unwrap_or((host_port, "853"));
        json!({
            "type": "tls",
            "tag": tag,
            "server": host,
            "server_port": port.parse::<u16>().unwrap_or(853),
        })
    } else if raw.starts_with("udp://") {
        let host_port = raw.trim_start_matches("udp://");
        let (host, port) = host_port.rsplit_once(':').unwrap_or((host_port, "53"));
        json!({
            "type": "udp",
            "tag": tag,
            "server": host,
            "server_port": port.parse::<u16>().unwrap_or(53),
        })
    } else if raw.parse::<std::net::IpAddr>().is_ok() || !raw.contains("://") {
        json!({
            "type": "udp",
            "tag": tag,
            "server": raw,
            "server_port": 53,
        })
    } else {
        return None;
    };

    if server_needs_domain_resolver(&server) {
        server
            .as_object_mut()
            .expect("mapped server is object")
            .insert("domain_resolver".into(), json!("local"));
    }
    Some(server)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn production_like_doc() -> Value {
        json!({
            "dns": {
                "enable": true,
                "ipv6": false,
                "nameserver": [
                    "1.0.0.1",
                    "9.9.9.9",
                    "tls://1.0.0.1",
                    "tls://9.9.9.9",
                    "https://dns.google/dns-query",
                    "https://dns.quad9.net/dns-query",
                ],
                "fake-ip-range": "198.18.0.0/15",
                "fake-ip-filter": [
                    "*.lan",
                    "*.local",
                    "*.msftconnecttest.com",
                    "*.msftncsi.com",
                    "time.example.com",
                ],
            }
        })
    }

    #[test]
    fn generic_shape_keeps_fakeip_and_local() {
        let (dns, warnings) = parse_dns_on(&production_like_doc(), false);
        assert!(warnings.is_empty());
        let dns = dns.expect("dns block");
        let tags: Vec<&str> = dns["servers"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["tag"].as_str())
            .collect();
        assert!(tags.contains(&"fakeip"));
        assert!(tags.contains(&"local"));
        let fakeip = dns["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["tag"] == "fakeip")
            .expect("fakeip server");
        assert_eq!(fakeip["type"], "fakeip");
        assert_eq!(fakeip["inet4_range"], "198.18.0.0/15");
        assert_eq!(dns["strategy"], "ipv4_only", "profile ipv6:false");
        assert_eq!(dns["servers"][0]["type"], "local", "local precedes fakeip");
        let udp = dns["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["tag"] == "dns-remote-0")
            .expect("bare nameserver");
        assert_eq!(udp["type"], "udp", "bare IP stays udp");
        let rules = dns["rules"].as_array().unwrap();
        assert!(
            rules.iter().any(|r| r["server"] == "fakeip"),
            "query_type → fakeip rule must exist"
        );
        assert!(
            rules.iter().any(|r| r["server"] == "local"),
            "fake-ip-filter suffixes resolve via local"
        );
    }

    #[test]
    fn windows_shape_forces_tcp_drops_fakeip_and_local() {
        let (dns, warnings) = parse_dns_on(&production_like_doc(), true);
        assert!(warnings.is_empty());
        let dns = dns.expect("dns block");
        let tags: Vec<&str> = dns["servers"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["tag"].as_str())
            .collect();
        assert!(
            !tags.contains(&"fakeip"),
            "fakeip is unreachable on Windows (V11); must not be emitted"
        );
        assert!(
            !tags.contains(&"local"),
            "local re-enters the TUN on Windows; must not be emitted"
        );
        for server in dns["servers"].as_array().unwrap() {
            assert_ne!(
                server["type"], "udp",
                "UDP upstreams are captured by the core's own TUN on Windows"
            );
            if server["type"] == "tls" {
                assert_eq!(server["server_port"], 853, "DoT upstreams dial 853");
            }
        }
        let converted = dns["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["tag"] == "dns-remote-0")
            .expect("bare nameserver");
        assert_eq!(
            converted["type"], "tls",
            "bare IP nameservers become DoT on Windows"
        );
        assert_eq!(
            converted["server_port"], 853,
            "converted UDP upstreams become DoT"
        );
        assert_eq!(dns["strategy"], "ipv4_only", "forced on Windows");
        let rules = dns["rules"].as_array().unwrap();
        assert!(
            !rules.iter().any(|r| r["server"] == "fakeip"),
            "no query_type → fakeip rule on Windows"
        );
        for rule in rules {
            assert_ne!(
                rule["server"], "local",
                "fake-ip-filter suffixes resolve via a TCP server on Windows"
            );
        }
        assert_eq!(
            dns["final"], "dns-remote-3",
            "the final must be the last IP-hosted TCP server (a domain-hosted final is a circular dependency)"
        );
        let doh = dns["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["tag"] == "dns-remote-4")
            .expect("DoH server");
        assert_eq!(
            doh["domain_resolver"], "dns-remote-3",
            "domain_resolver rewired to the IP-hosted anchor, never local"
        );
    }

    #[test]
    fn windows_shape_rewires_domain_resolver_to_the_final_tag() {
        let doc = json!({
            "dns": {
                "nameserver": ["9.9.9.9", "https://dns.google/dns-query"],
            }
        });
        let (dns, _) = parse_dns_on(&doc, true);
        let dns = dns.expect("dns block");
        let doh = dns["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["tag"] == "dns-remote-1")
            .expect("DoH server");
        assert_eq!(
            dns["final"], "dns-remote-0",
            "a domain-hosted final must fall back to the IP-hosted anchor"
        );
        assert_eq!(
            doh["domain_resolver"], "dns-remote-0",
            "domain host resolves via the IP-hosted anchor, never local"
        );
    }

    #[test]
    fn normalize_dns_on_rewrites_a_stale_cached_profile() {
        // A profile parsed by an older binary keeps the old shape (fakeip +
        // local + UDP + domain-hosted final). Loading must re-apply the
        // Windows shape; off-Windows it stays untouched.
        let mut profile = NormalizedProfile::from_nodes_only(vec![]);
        profile.dns = Some(json!({
            "servers": [
                { "type": "local", "tag": "local" },
                { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.1/16" },
                { "type": "udp", "tag": "dns-remote-0", "server": "1.0.0.1", "server_port": 53 },
                { "type": "tls", "tag": "dns-remote-1", "server": "9.9.9.9", "server_port": 853 },
                { "type": "https", "tag": "dns-remote-2", "server": "dns.google", "domain_resolver": "local" },
            ],
            "rules": [
                { "query_type": ["A", "AAAA"], "server": "fakeip" },
                { "domain_suffix": ["lan"], "server": "local" },
            ],
            "final": "dns-remote-2",
            "strategy": "prefer_ipv4",
        }));

        normalize_dns_on(&mut profile, false);
        assert_eq!(
            profile.dns.as_ref().unwrap()["servers"][0]["type"],
            "local",
            "off-Windows must be a no-op"
        );

        normalize_dns_on(&mut profile, true);
        let dns = profile.dns.expect("dns block kept");
        let servers = dns["servers"].as_array().unwrap();
        let tags: Vec<&str> = servers.iter().filter_map(|s| s["tag"].as_str()).collect();
        assert!(!tags.contains(&"fakeip"), "fakeip dropped");
        assert!(!tags.contains(&"local"), "local dropped");
        let udp = servers
            .iter()
            .find(|s| s["tag"] == "dns-remote-0")
            .expect("converted upstream");
        assert_eq!(udp["type"], "tls", "UDP upstream becomes DoT");
        assert_eq!(udp["server_port"], 853);
        assert_eq!(
            dns["final"], "dns-remote-1",
            "final = last IP-hosted server"
        );
        assert_eq!(dns["strategy"], "ipv4_only");
        let doh = servers
            .iter()
            .find(|s| s["tag"] == "dns-remote-2")
            .expect("DoH server");
        assert_eq!(
            doh["domain_resolver"], "dns-remote-1",
            "domain host resolves via the IP-hosted anchor, never local"
        );
        let rules = dns["rules"].as_array().unwrap();
        assert!(
            !rules.iter().any(|r| r["server"] == "fakeip"),
            "fakeip rule dropped"
        );
        assert!(
            rules.iter().any(|r| r["server"] == "dns-remote-1"),
            "fake-ip-filter suffixes resolve via the anchor"
        );
    }

    #[test]
    fn normalize_dns_on_falls_back_to_the_builtin_anchor() {
        // Only unusable servers remain: the block is kept with the builtin
        // DoT anchor (mirrors parse_dns_on) instead of being dropped.
        let mut profile = NormalizedProfile::from_nodes_only(vec![]);
        profile.dns = Some(json!({
            "servers": [
                { "type": "local", "tag": "local" },
                { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.1/16" },
            ],
            "final": "local",
        }));
        normalize_dns_on(&mut profile, true);
        let dns = profile.dns.expect("block kept with the builtin anchor");
        assert_eq!(dns["final"], "dns-remote-anchor");
        assert_eq!(dns["servers"][0]["server"], "1.1.1.1");
        assert_eq!(dns["servers"][0]["type"], "tls");
    }

    #[test]
    fn normalize_dns_on_preserves_non_local_tagged_local_and_clears_alpn() {
        let mut profile = NormalizedProfile::from_nodes_only(vec![]);
        profile.dns = Some(json!({
            "servers": [
                { "type": "https", "tag": "local", "server": "223.5.5.5" },
                {
                    "type": "quic",
                    "tag": "doq",
                    "server": "9.9.9.9",
                    "tls": { "enabled": true, "alpn": ["doq"] }
                },
                {
                    "type": "h3",
                    "tag": "doh3",
                    "server": "dns.google",
                    "domain_resolver": "local",
                    "tls": { "enabled": true, "alpn": ["h3"] }
                }
            ],
            "rules": [
                { "domain_suffix": ["cn"], "server": "local" }
            ],
            "final": "doq",
        }));
        normalize_dns_on(&mut profile, true);
        let dns = profile.dns.expect("dns block");
        let servers = dns["servers"].as_array().unwrap();
        let doq = servers.iter().find(|s| s["tag"] == "doq").unwrap();
        assert_eq!(doq["type"], "tls");
        assert!(doq["tls"].get("alpn").is_none());
        let doh3 = servers.iter().find(|s| s["tag"] == "doh3").unwrap();
        assert_eq!(doh3["type"], "https");
        assert!(doh3["tls"].get("alpn").is_none());
        assert_eq!(doh3["domain_resolver"], "local");
        assert_eq!(dns["rules"][0]["server"], "local");
    }
}
