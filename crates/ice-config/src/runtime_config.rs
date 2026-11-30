// SPDX-License-Identifier: GPL-3.0-or-later

//! Generated sing-box config whose outbound trees are not deep-copied on emit (PERF-1).

use serde::ser::{SerializeSeq, SerializeStruct, Serializer};
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;

/// Final runtime config written to `config.json`.
///
/// `outbounds` keep the profile's `Arc<Value>` when the object is unchanged
/// (tag already set, no selector default patch). Serialization walks each
/// `Arc` by reference so the production path never builds a second outbound
/// `Value` tree.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub log: Value,
    pub dns: Value,
    pub inbounds: Vec<Value>,
    pub outbounds: Vec<Arc<Value>>,
    /// sing-box 1.13 WireGuard endpoints. Empty on configs that have no
    /// WireGuard node, and omitted from JSON in that case so desktop output
    /// stays unchanged.
    pub endpoints: Vec<Value>,
    pub route: Value,
    pub experimental: Value,
}

impl RuntimeConfig {
    /// Pretty-print without first materializing a root `Value`.
    pub fn to_pretty_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Test / debug helper: clone into a `Value` tree.
    pub fn to_json_value(&self) -> Result<Value, serde_json::Error> {
        serde_json::to_value(self)
    }
}

impl Serialize for RuntimeConfig {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let fields = if self.endpoints.is_empty() { 6 } else { 7 };
        let mut state = serializer.serialize_struct("RuntimeConfig", fields)?;
        state.serialize_field("log", &self.log)?;
        state.serialize_field("dns", &self.dns)?;
        state.serialize_field("inbounds", &self.inbounds)?;
        state.serialize_field("outbounds", &OutboundList(&self.outbounds))?;
        if !self.endpoints.is_empty() {
            state.serialize_field("endpoints", &self.endpoints)?;
        }
        state.serialize_field("route", &self.route)?;
        state.serialize_field("experimental", &self.experimental)?;
        state.end()
    }
}

struct OutboundList<'a>(&'a [Arc<Value>]);

impl Serialize for OutboundList<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for outbound in self.0 {
            seq.serialize_element(outbound.as_ref())?;
        }
        seq.end()
    }
}

/// Cheap `Arc` clone when `tag` is already correct; otherwise clone-on-write.
pub(crate) fn tagged_outbound(src: &Arc<Value>, tag: &str) -> Arc<Value> {
    if src.get("tag").and_then(|v| v.as_str()) == Some(tag) {
        return Arc::clone(src);
    }
    let mut value = (**src).clone();
    if let Some(obj) = value.as_object_mut() {
        obj.insert("tag".into(), Value::String(tag.to_string()));
    }
    Arc::new(value)
}

/// Tag an outbound and apply the Hysteria2 handshake compatibility pin.
///
/// sing-box 1.14 parrots Chrome's QUIC fingerprint for Hysteria2 by default.
/// Chrome does not advertise Ed25519, so a server using an Ed25519 certificate
/// fails the handshake. Share links cannot carry the certificate key type;
/// self-signed (`tls.insecure`) and pinned (`certificate_public_key_sha256`)
/// nodes are the likely Ed25519 population, so they keep the pre-1.14
/// handshake. Normal CA-issued nodes keep the new fingerprint, and an explicit
/// `disable_chrome_parrot` in the profile always wins.
pub(crate) fn prepared_outbound(src: &Arc<Value>, tag: &str) -> Arc<Value> {
    let outbound = tagged_outbound(src, tag);
    if outbound.get("type").and_then(Value::as_str) != Some("hysteria2")
        || outbound.get("disable_chrome_parrot").is_some()
        || !hysteria2_tls_is_nonstandard(outbound.get("tls"))
    {
        return outbound;
    }
    let mut value = (*outbound).clone();
    if let Some(obj) = value.as_object_mut() {
        obj.insert("disable_chrome_parrot".into(), Value::Bool(true));
    }
    Arc::new(value)
}

fn hysteria2_tls_is_nonstandard(tls: Option<&Value>) -> bool {
    let Some(tls) = tls else {
        return false;
    };
    let insecure = tls.get("insecure").and_then(Value::as_bool) == Some(true);
    let pinned = match tls.get("certificate_public_key_sha256") {
        Some(Value::Array(values)) => !values.is_empty(),
        Some(Value::String(value)) => !value.is_empty(),
        _ => false,
    };
    insecure || pinned
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tagged_outbound_reuses_arc_when_tag_matches() {
        let src = Arc::new(json!({"type": "socks", "tag": "n1", "server": "127.0.0.1"}));
        let out = tagged_outbound(&src, "n1");
        assert!(Arc::ptr_eq(&src, &out));
    }

    #[test]
    fn hysteria2_self_signed_or_pinned_nodes_disable_chrome_parrot() {
        let insecure = Arc::new(json!({
            "type": "hysteria2",
            "server": "hy2.example",
            "server_port": 443,
            "tls": { "enabled": true, "insecure": true }
        }));
        let out = prepared_outbound(&insecure, "n1");
        assert_eq!(out["tag"], "n1");
        assert_eq!(out["disable_chrome_parrot"], true);

        let pinned = Arc::new(json!({
            "type": "hysteria2",
            "server": "hy2.example",
            "server_port": 443,
            "tls": {
                "enabled": true,
                "certificate_public_key_sha256": ["0123456789abcdef"]
            }
        }));
        assert_eq!(
            prepared_outbound(&pinned, "n2")["disable_chrome_parrot"],
            true
        );

        let standard = Arc::new(json!({
            "type": "hysteria2",
            "server": "hy2.example",
            "server_port": 443,
            "tls": { "enabled": true, "server_name": "hy2.example" }
        }));
        assert!(prepared_outbound(&standard, "n3")
            .get("disable_chrome_parrot")
            .is_none());

        let explicit = Arc::new(json!({
            "type": "hysteria2",
            "server": "hy2.example",
            "server_port": 443,
            "disable_chrome_parrot": false,
            "tls": { "enabled": true, "insecure": true }
        }));
        assert_eq!(
            prepared_outbound(&explicit, "n4")["disable_chrome_parrot"],
            false
        );
    }

    #[test]
    fn serialize_pretty_walks_arc_outbounds() {
        let cfg = RuntimeConfig {
            log: json!({"level": "warn"}),
            dns: json!({"final": "local"}),
            inbounds: vec![json!({"type": "mixed", "tag": "mixed-in"})],
            outbounds: vec![Arc::new(json!({"type": "direct", "tag": "direct"}))],
            endpoints: Vec::new(),
            route: json!({"final": "direct"}),
            experimental: json!({"clash_api": {}}),
        };
        let text = cfg.to_pretty_json().expect("pretty");
        assert!(text.contains("\"tag\": \"direct\""));
        let value = cfg.to_json_value().expect("value");
        assert_eq!(value["outbounds"][0]["tag"], "direct");
        assert!(value.get("endpoints").is_none());
    }
}
