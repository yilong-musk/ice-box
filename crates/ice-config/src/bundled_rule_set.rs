// SPDX-License-Identifier: GPL-3.0-or-later

//! Well-known GeoIP / GeoSite rule-set names, and the mapping from their
//! upstream URLs onto those names.
//!
//! The app does not ship the files. A remote rule-set URL on the Loyalsoldier
//! GeoIP or SagerNet GeoSite upstream maps onto a file stem. The config
//! builder uses a local file with that stem only when one is already on disk;
//! otherwise the subscription downloads it (`remote_rule_set.rs`). Recognition
//! is strict: an exact host and path layout, no query string, binary format,
//! and a stem that matches the GeoIP / GeoSite grammar. The sing-box core
//! never fetches a rule-set.

use serde_json::{json, Value};

/// Profile rule-set `type` for a bundled file: `{"type": "bundled", "tag":
/// <provider tag>, "name": "geosite-us"}`.
pub const BUNDLED_RULE_SET_TYPE: &str = "bundled";

/// Canonical upstream of GeoIP files (`<code>.srs`), used when a
/// profile is shared as a portable document.
pub const GEOIP_RULE_SET_BASE: &str =
    "https://raw.githubusercontent.com/Loyalsoldier/geoip/release/srs";
/// Canonical upstream of GeoSite files.
pub const GEOSITE_RULE_SET_BASE: &str =
    "https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set";

const JSDELIVR_HOSTS: &[&str] = &[
    "cdn.jsdelivr.net",
    "fastly.jsdelivr.net",
    "gcore.jsdelivr.net",
    "testingcf.jsdelivr.net",
];

/// Whether `name` is a GeoIP or GeoSite file stem.
///
/// `geoip-` plus a two-letter country code, or `geosite-` plus a category of
/// at most 128 bytes. Category bytes are lowercase ASCII, digits, or
/// `-_!@.`, and the category must not contain `..`.
pub fn is_bundled_rule_set(name: &str) -> bool {
    if let Some(code) = name.strip_prefix("geoip-") {
        return code.len() == 2 && code.bytes().all(|byte| byte.is_ascii_lowercase());
    }
    let Some(category) = name.strip_prefix("geosite-") else {
        return false;
    };
    !category.is_empty()
        && category.len() <= 128
        && !category.contains("..")
        && category.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_!@.".contains(&byte)
        })
}

/// The bundled file stem of a `bundled` profile rule-set, when it names one.
pub fn bundled_rule_set_name(set: &Value) -> Option<&str> {
    if set.get("type").and_then(Value::as_str) != Some(BUNDLED_RULE_SET_TYPE) {
        return None;
    }
    set.get("name")
        .and_then(Value::as_str)
        .filter(|name| is_bundled_rule_set(name))
}

/// Rewrite a subscription's `remote` rule-set onto a bundled file. Returns
/// the `bundled` marker, keeping the provider's tag, or `None` when the set
/// is not a recognized remote copy of a bundled file.
pub fn bundled_marker_for_remote(set: &Value) -> Option<Value> {
    let obj = set.as_object()?;
    if obj.get("type").and_then(Value::as_str) != Some("remote") {
        return None;
    }
    if obj
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(|format| format != "binary")
    {
        return None;
    }
    let tag = obj.get("tag").and_then(Value::as_str)?;
    let url = obj.get("url").and_then(Value::as_str)?;
    let name = bundled_name_for_url(url)?;
    Some(json!({ "type": BUNDLED_RULE_SET_TYPE, "tag": tag, "name": name }))
}

/// The portable remote form of a `bundled` profile rule-set, pointing at the
/// canonical upstream of the bundled file.
pub fn portable_remote_for_bundled(set: &Value) -> Option<Value> {
    let name = bundled_rule_set_name(set)?;
    let tag = set.get("tag").and_then(Value::as_str)?;
    Some(json!({
        "type": "remote",
        "tag": tag,
        "format": "binary",
        "url": upstream_url(name),
    }))
}

/// Upstream URL of a bundled file stem (`geoip-us`, `geosite-netflix`).
pub(crate) fn upstream_url(name: &str) -> String {
    match name.strip_prefix("geoip-") {
        Some(code) => format!("{GEOIP_RULE_SET_BASE}/{code}.srs"),
        None => format!("{GEOSITE_RULE_SET_BASE}/{name}.srs"),
    }
}

/// The file stem a remote rule-set URL names on a known upstream.
///
/// Recognized layouts, on `raw.githubusercontent.com`, `github.com/<o>/<r>/raw`
/// and the jsDelivr GitHub mirrors:
/// - `SagerNet/sing-geosite`, branch `rule-set`, file
///   `geosite-<category>.srs`.
/// - `Loyalsoldier/geoip`, branch `release`, file `srs/<code>.srs` for a
///   two-letter country code, as `geoip-<code>`.
///
/// Another GeoIP source (SagerNet/sing-geoip, MetaCubeX) is not mapped, as
/// its ranges differ. The stem must also match [`is_bundled_rule_set`].
pub fn bundled_name_for_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    if rest.contains(['?', '#', '\\']) || rest.contains("..") || rest.contains("%") {
        return None;
    }
    let (host, path) = rest.split_once('/')?;
    let host = host.to_ascii_lowercase();
    // Normalize to `<owner>/<repo>/<branch>/<file path>`.
    let segments: Vec<&str> = path.split('/').collect();
    let normalized: Vec<&str> = match host.as_str() {
        "raw.githubusercontent.com" => segments,
        "github.com" => match segments.as_slice() {
            [owner, repo, "raw", rest @ ..] => [&[*owner, *repo][..], rest].concat(),
            _ => return None,
        },
        host if JSDELIVR_HOSTS.contains(&host) => match segments.as_slice() {
            ["gh", owner, repo_ref, rest @ ..] => {
                let (repo, branch) = repo_ref.split_once('@')?;
                [&[*owner, repo, branch][..], rest].concat()
            }
            _ => return None,
        },
        _ => return None,
    };
    let name = match normalized.as_slice() {
        ["SagerNet", "sing-geosite", "rule-set", file] => {
            let stem = file.strip_suffix(".srs")?;
            stem.starts_with("geosite-").then(|| stem.to_string())?
        }
        ["Loyalsoldier", "geoip", "release", "srs", file] => {
            let code = file.strip_suffix(".srs")?;
            if code.len() != 2 || !code.bytes().all(|b| b.is_ascii_lowercase()) {
                return None;
            }
            format!("geoip-{code}")
        }
        _ => return None,
    };
    is_bundled_rule_set(&name).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_the_upstream_layouts_of_bundled_files() {
        for (url, name) in [
            (
                "https://testingcf.jsdelivr.net/gh/SagerNet/sing-geosite@rule-set/geosite-us.srs",
                "geosite-us",
            ),
            (
                "https://cdn.jsdelivr.net/gh/SagerNet/sing-geosite@rule-set/geosite-category-ads-all.srs",
                "geosite-category-ads-all",
            ),
            (
                "https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-geolocation-!us.srs",
                "geosite-geolocation-!us",
            ),
            (
                "https://cdn.jsdelivr.net/gh/SagerNet/sing-geosite@rule-set/geosite-bahamut.srs",
                "geosite-bahamut",
            ),
            (
                "https://github.com/Loyalsoldier/geoip/raw/release/srs/us.srs",
                "geoip-us",
            ),
            (
                "https://testingcf.jsdelivr.net/gh/Loyalsoldier/geoip@release/srs/us.srs",
                "geoip-us",
            ),
            (
                "https://raw.githubusercontent.com/Loyalsoldier/geoip/release/srs/jp.srs",
                "geoip-jp",
            ),
        ] {
            assert_eq!(bundled_name_for_url(url).as_deref(), Some(name), "{url}");
        }
    }

    #[test]
    fn rejects_anything_else() {
        for url in [
            // Not a two-letter country code.
            "https://testingcf.jsdelivr.net/gh/Loyalsoldier/geoip@release/srs/private.srs",
            // Not the bundled GeoIP source.
            "https://raw.githubusercontent.com/SagerNet/sing-geoip/rule-set/geoip-us.srs",
            "https://testingcf.jsdelivr.net/gh/MetaCubeX/meta-rules-dat@sing/geo/geoip/us.srs",
            // Wrong branch, repo, prefix or format.
            "https://cdn.jsdelivr.net/gh/SagerNet/sing-geosite@main/geosite-us.srs",
            "https://cdn.jsdelivr.net/gh/SagerNet/sing-geosite@rule-set/geoip-us.srs",
            "https://cdn.jsdelivr.net/gh/someone/sing-geosite@rule-set/geosite-us.srs",
            "https://cdn.jsdelivr.net/gh/SagerNet/sing-geosite@rule-set/geosite-us.json",
            // Wrong scheme, host, extra segments, query or escapes.
            "http://cdn.jsdelivr.net/gh/SagerNet/sing-geosite@rule-set/geosite-us.srs",
            "https://ghproxy.example/https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-us.srs",
            "https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/x/geosite-us.srs",
            "https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-us.srs?v=1",
            "https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-%63n.srs",
            "https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/../geosite-us.srs",
        ] {
            assert_eq!(bundled_name_for_url(url), None, "{url}");
        }
    }

    #[test]
    fn marker_keeps_the_provider_tag_and_requires_binary_remote() {
        let set = json!({
            "type": "remote", "tag": "us-site", "format": "binary",
            "url": "https://cdn.jsdelivr.net/gh/SagerNet/sing-geosite@rule-set/geosite-us.srs",
            "download_detour": "proxy"
        });
        let marker = bundled_marker_for_remote(&set).expect("marker");
        assert_eq!(
            marker,
            json!({ "type": "bundled", "tag": "us-site", "name": "geosite-us" })
        );
        assert_eq!(bundled_rule_set_name(&marker), Some("geosite-us"));

        let mut source = set.clone();
        source["format"] = json!("source");
        assert_eq!(bundled_marker_for_remote(&source), None);
        let mut local = set;
        local["type"] = json!("local");
        assert_eq!(bundled_marker_for_remote(&local), None);
    }

    #[test]
    fn a_marker_name_must_match_the_stem_grammar() {
        let marker = json!({ "type": "bundled", "tag": "x", "name": "../../etc/passwd" });
        assert_eq!(bundled_rule_set_name(&marker), None);
        assert_eq!(portable_remote_for_bundled(&marker), None);
        let ok = json!({ "type": "bundled", "tag": "x", "name": "geosite-bahamut" });
        assert_eq!(bundled_rule_set_name(&ok), Some("geosite-bahamut"));
        assert!(is_bundled_rule_set("geoip-ir"));
        assert!(!is_bundled_rule_set("geoip-private"));
        assert!(!is_bundled_rule_set("geosite-../x"));
        assert!(!is_bundled_rule_set("geosite-"));
    }

    #[test]
    fn portable_form_points_at_the_canonical_upstream() {
        let marker = json!({ "type": "bundled", "tag": "us-ip", "name": "geoip-us" });
        assert_eq!(
            portable_remote_for_bundled(&marker).unwrap(),
            json!({
                "type": "remote", "tag": "us-ip", "format": "binary",
                "url": "https://raw.githubusercontent.com/Loyalsoldier/geoip/release/srs/us.srs"
            })
        );
    }
}
