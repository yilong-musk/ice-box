// SPDX-License-Identifier: GPL-3.0-or-later

//! Public DNS-over-TLS resolvers used when a profile does not supply one.
//!
//! Candidates are tried in a fixed order. Earlier resolvers win when they
//! answer, regardless of which response arrives first. Callers pass the
//! chosen [`SelectedDot`] into the config builder. With no selection, the
//! fallback pair is Cloudflare and Quad9.

use serde_json::{json, Value};

/// One IP-literal DoT resolver and the name on its certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DotResolver {
    pub address: &'static str,
    pub server_name: &'static str,
}

/// Preference order. The probe keeps the first two that answer. The first
/// five are global public resolvers and win whenever they answer. The last
/// two are used only when no earlier handshake succeeds.
pub const DOT_CANDIDATES: &[DotResolver] = &[
    DotResolver {
        address: "1.1.1.1",
        server_name: "cloudflare-dns.com",
    },
    DotResolver {
        address: "9.9.9.9",
        server_name: "dns.quad9.net",
    },
    DotResolver {
        address: "8.8.8.8",
        server_name: "dns.google",
    },
    DotResolver {
        address: "94.140.14.14",
        server_name: "dns.adguard-dns.com",
    },
    DotResolver {
        address: "194.242.2.2",
        server_name: "dns.mullvad.net",
    },
    DotResolver {
        address: "223.5.5.5",
        server_name: "dns.alidns.com",
    },
    DotResolver {
        address: "1.12.12.12",
        server_name: "dot.pub",
    },
];

/// Used when the probe cannot run. Same pair the TUN backends install if the
/// runtime does not pass a selection.
pub const FALLBACK_DOT_RESOLVERS: [DotResolver; 2] = [DOT_CANDIDATES[0], DOT_CANDIDATES[1]];

/// Profile-DNS field marking the Windows IP anchor this crate injected.
/// Stripped before the config is emitted.
pub const BUILTIN_DOT_ANCHOR_FIELD: &str = "__ice_builtin_dot_anchor";

/// Resolvers chosen for one build. `secondary` is absent when only one
/// candidate answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectedDot {
    pub primary: DotResolver,
    pub secondary: Option<DotResolver>,
}

impl SelectedDot {
    pub fn fallback() -> Self {
        Self {
            primary: FALLBACK_DOT_RESOLVERS[0],
            secondary: Some(FALLBACK_DOT_RESOLVERS[1]),
        }
    }

    /// Addresses to install as system DNS. One entry when only the primary
    /// answered.
    pub fn addresses(self) -> Vec<String> {
        let mut addresses = vec![self.primary.address.to_string()];
        if let Some(secondary) = self.secondary {
            if secondary.address != self.primary.address {
                addresses.push(secondary.address.to_string());
            }
        }
        addresses
    }
}

/// Keep the first two candidates whose `reached` flag is set.
///
/// `reached` lines up with [`DOT_CANDIDATES`]. A shorter slice ignores the
/// remaining candidates.
pub fn select_dot_resolvers(reached: &[bool]) -> Option<SelectedDot> {
    let mut chosen = Vec::new();
    for (resolver, ok) in DOT_CANDIDATES.iter().copied().zip(reached.iter().copied()) {
        if ok {
            chosen.push(resolver);
            if chosen.len() == 2 {
                break;
            }
        }
    }
    let primary = *chosen.first()?;
    Some(SelectedDot {
        primary,
        secondary: chosen.get(1).copied(),
    })
}

fn dot_server_value(resolver: DotResolver, tag: &str) -> Value {
    json!({
        "type": "tls",
        "tag": tag,
        "server": resolver.address,
        "server_port": 853,
        "tls": {
            "enabled": true,
            "server_name": resolver.server_name,
        },
    })
}

fn push_secondary(servers: &mut Vec<Value>, selected: SelectedDot, tag: &str) {
    let Some(secondary) = selected.secondary else {
        return;
    };
    if secondary.address != selected.primary.address {
        servers.push(dot_server_value(secondary, tag));
    }
}

fn fresh_dot_tag(servers: &[Value]) -> String {
    for index in 0..64 {
        let tag = format!("dns-remote-{index}");
        let taken = servers
            .iter()
            .any(|server| server.get("tag").and_then(Value::as_str) == Some(tag.as_str()));
        if !taken {
            return tag;
        }
    }
    "dns-remote-extra".to_string()
}

/// Windows minimal DNS block for `selected`.
pub(crate) fn windows_minimal_dns_block(selected: SelectedDot) -> Value {
    let mut servers = vec![dot_server_value(selected.primary, "dns-remote-0")];
    push_secondary(&mut servers, selected, "dns-remote-1");
    json!({
        "servers": servers,
        "final": "dns-remote-0",
        "strategy": "ipv4_only",
    })
}

/// Point a built-in Windows anchor at `selected` and drop the marker.
///
/// The anchor stays `final`. A secondary resolver is appended when the probe
/// found one. An anchor the profile itself named is left alone. The marker is
/// removed either way so sing-box never sees it.
pub(crate) fn apply_selected_dot_anchor(dns: &mut Value, selected: SelectedDot) {
    let Some(servers) = dns
        .get_mut("servers")
        .and_then(|value| value.as_array_mut())
    else {
        return;
    };
    let mut rewrote = false;
    for server in servers.iter_mut() {
        let marked = server
            .get(BUILTIN_DOT_ANCHOR_FIELD)
            .and_then(Value::as_bool)
            == Some(true);
        if let Some(object) = server.as_object_mut() {
            object.remove(BUILTIN_DOT_ANCHOR_FIELD);
        }
        if !marked {
            continue;
        }
        let tag = server
            .get("tag")
            .and_then(Value::as_str)
            .unwrap_or("dns-remote-0")
            .to_string();
        *server = dot_server_value(selected.primary, &tag);
        rewrote = true;
    }
    if rewrote {
        let tag = fresh_dot_tag(servers);
        push_secondary(servers, selected, &tag);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_candidates_win_over_later_ones() {
        let selected = select_dot_resolvers(&[false, false, true, true, true]).expect("two");
        assert_eq!(selected.primary.address, "8.8.8.8");
        assert_eq!(
            selected.secondary.map(|resolver| resolver.address),
            Some("94.140.14.14")
        );
    }

    #[test]
    fn the_first_two_successes_are_kept_in_preference_order() {
        let selected = select_dot_resolvers(&[true, true, true, true, true]).expect("pair");
        assert_eq!(selected.addresses(), vec!["1.1.1.1", "9.9.9.9"]);
    }

    #[test]
    fn a_single_success_is_used_alone() {
        let selected = select_dot_resolvers(&[false, false, false, false, true]).expect("one");
        assert_eq!(selected.secondary, None);
        assert_eq!(selected.addresses(), vec!["194.242.2.2"]);
    }

    #[test]
    fn the_last_two_are_used_only_after_the_first_five_miss() {
        let mut reached = vec![false; DOT_CANDIDATES.len()];
        let tail = reached.len() - 2;
        reached[tail] = true;
        reached[tail + 1] = true;
        let selected = select_dot_resolvers(&reached).expect("pair");
        assert_eq!(selected.addresses(), vec!["223.5.5.5", "1.12.12.12"]);
    }

    #[test]
    fn no_success_selects_nothing() {
        assert!(select_dot_resolvers(&[false, false, false, false, false]).is_none());
    }

    #[test]
    fn fallback_block_names_the_certificate() {
        let block = windows_minimal_dns_block(SelectedDot::fallback());
        assert_eq!(block["final"], "dns-remote-0");
        assert_eq!(block["servers"][0]["server"], "1.1.1.1");
        assert_eq!(
            block["servers"][0]["tls"]["server_name"],
            "cloudflare-dns.com"
        );
        assert_eq!(block["servers"][1]["server"], "9.9.9.9");
        assert_eq!(block["servers"][1]["tls"]["server_name"], "dns.quad9.net");
    }

    #[test]
    fn an_explicit_selection_replaces_the_fallback_block() {
        let selected = select_dot_resolvers(&[true, false, true, false, false]).expect("pair");
        let block = windows_minimal_dns_block(selected);
        assert_eq!(block["servers"][0]["server"], "1.1.1.1");
        assert_eq!(
            block["servers"][0]["tls"]["server_name"],
            "cloudflare-dns.com"
        );
        assert_eq!(block["servers"][1]["server"], "8.8.8.8");
    }

    #[test]
    fn a_builtin_anchor_is_rewritten_and_a_profile_server_is_not() {
        let mut dns = json!({
            "servers": [
                {
                    "type": "tls",
                    "tag": "dns-remote-anchor",
                    "server": "8.8.4.4",
                    "server_port": 853,
                    "__ice_builtin_dot_anchor": true,
                },
                { "type": "tls", "tag": "user", "server": "8.8.4.4", "server_port": 853 },
            ],
        });
        let selected = select_dot_resolvers(&[true, false, false, false, false]).expect("one");
        apply_selected_dot_anchor(&mut dns, selected);
        assert!(dns["servers"][0].get(BUILTIN_DOT_ANCHOR_FIELD).is_none());
        assert_eq!(dns["servers"][0]["server"], "1.1.1.1");
        assert_eq!(
            dns["servers"][0]["tls"]["server_name"],
            "cloudflare-dns.com"
        );
        assert_eq!(dns["servers"].as_array().unwrap().len(), 2);
        assert_eq!(dns["servers"][1]["server"], "8.8.4.4");
        assert!(dns["servers"][1].get("tls").is_none());
    }

    #[test]
    fn a_builtin_anchor_keeps_final_and_appends_the_secondary() {
        let mut dns = json!({
            "servers": [
                {
                    "type": "tls",
                    "tag": "dns-remote-anchor",
                    "server": "8.8.4.4",
                    "server_port": 853,
                    "__ice_builtin_dot_anchor": true,
                },
            ],
            "final": "dns-remote-anchor",
        });
        let selected = select_dot_resolvers(&[true, true, false, false, false]).expect("pair");
        apply_selected_dot_anchor(&mut dns, selected);
        assert_eq!(dns["final"], "dns-remote-anchor");
        assert_eq!(dns["servers"][0]["server"], "1.1.1.1");
        assert_eq!(dns["servers"][0]["tag"], "dns-remote-anchor");
        assert_eq!(dns["servers"][1]["server"], "9.9.9.9");
        assert_eq!(dns["servers"][1]["tls"]["server_name"], "dns.quad9.net");
        assert!(dns["servers"][1].get(BUILTIN_DOT_ANCHOR_FIELD).is_none());
    }
}
