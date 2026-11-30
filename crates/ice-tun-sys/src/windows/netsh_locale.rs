// SPDX-License-Identifier: GPL-3.0-or-later

//! Exact phrases `netsh` prints for link state and DNS source.
//!
//! A phrase matches only as a whole whitespace-separated window. A longer
//! window wins, and a down phrase wins over an up phrase of the same length.
//! `disconnected` does not match `connected`, and `未接続` does not match
//! `接続`. An unrecognized phrase is not up.
//!
//! The lists are the words ice-box accepts. They are not a transcript of
//! every Windows language pack. Callers that need a row when the phrase is
//! missing treat the link as down.

use super::DnsSource;

/// Maximum words in one accepted phrase (`đã ngắt kết nối`).
const MAX_PHRASE_WORDS: usize = 4;

const LINK_UP: &[&[&str]] = &[
    &["connected"],
    &["conectado"],
    &["connecté"],
    &["connecte"],
    &["verbunden"],
    &["bağlı"],
    &["bagli"],
    &["terhubung"],
    &["tersambung"],
    &["подключено"],
    &["підключено"],
    &["متصل"],
    &["接続済み"],
    &["接続"],
    &["연결됨"],
    &["已连接"],
    &["已連線"],
    &["đã", "kết", "nối"],
    &["da", "ket", "noi"],
    &["podłączono"],
    &["podlaczono"],
    &["pripojeno"],
    &["připojeno"],
    &["verbonden"],
    &["ansluten"],
    &["tilkoblet"],
    &["connesso"],
    &["συνδεδεμένο"],
    &["συνδεδεμένη"],
];

const LINK_DOWN: &[&[&str]] = &[
    &["disconnected"],
    &["desconectado"],
    &["déconnecté"],
    &["deconnecte"],
    &["getrennt"],
    &["nicht", "verbunden"],
    &["bağlı", "değil"],
    &["bagli", "degil"],
    &["terputus"],
    &["отключено"],
    &["відключено"],
    &["غير", "متصل"],
    &["قطع", "شده"],
    &["切断済み"],
    &["切断"],
    &["연결", "끊김"],
    &["已断开连接"],
    &["已断开"],
    &["已中斷連線"],
    &["已斷線"],
    &["đã", "ngắt", "kết", "nối"],
    &["da", "ngat", "ket", "noi"],
    &["odłączono"],
    &["odlaczono"],
    &["odpojeno"],
    &["odpřipojeno"],
    &["verbinding", "verbroken"],
    &["niet", "verbonden"],
    &["frånkopplad"],
    &["frakoblet"],
    &["disconnesso"],
    &["αποσυνδεδεμένο"],
    &["αποσυνδεδεμένη"],
];

/// Whole tokens, after a trailing colon is removed. ASCII words are not
/// prefixes: `static` does not match `statistical`. CJK words are, because
/// `静态` is glued onto `静态配置的`.
const DNS_STATIC: &[&str] = &[
    "static",
    "statically",
    "statique",
    "statisch",
    "estático",
    "estatico",
    "statis",
    "tĩnh",
    "tinh",
    "statik",
    "статический",
    "статически",
    "статичний",
    "ثابت",
    "ایستا",
    "静的",
    "정적",
    "静态",
    "靜態",
    "statyczny",
    "statyczna",
    "statycznie",
    "staticky",
    "statická",
    "vast",
    "statiskt",
    "statisk",
    "fast",
    "statico",
    "στατικά",
    "στατικός",
];

fn token_key(token: &str) -> String {
    token
        .trim_matches(|ch: char| matches!(ch, ':' | '：' | ','))
        .to_lowercase()
}

fn window_eq(tokens: &[&str], start: usize, phrase: &[&str]) -> bool {
    phrase
        .iter()
        .zip(tokens.iter().skip(start))
        .all(|(marker, token)| token_key(token) == *marker)
}

/// Longest exact link phrase starting at `start`. `(up, word count)`.
pub(super) fn link_phrase_at(tokens: &[&str], start: usize) -> Option<(bool, usize)> {
    let available = tokens.len().saturating_sub(start);
    if available == 0 {
        return None;
    }
    let max = available.min(MAX_PHRASE_WORDS);
    for len in (1..=max).rev() {
        let matches = |phrases: &[&[&str]]| {
            phrases
                .iter()
                .any(|phrase| phrase.len() == len && window_eq(tokens, start, phrase))
        };
        if matches(LINK_DOWN) {
            return Some((false, len));
        }
        if matches(LINK_UP) {
            return Some((true, len));
        }
    }
    None
}

/// First exact link phrase at or after `min_start`. `(up, start, word count)`.
pub(super) fn find_link_phrase(tokens: &[&str], min_start: usize) -> Option<(bool, usize, usize)> {
    for start in min_start..tokens.len() {
        if let Some((up, len)) = link_phrase_at(tokens, start) {
            return Some((up, start, len));
        }
    }
    None
}

/// `(name, up)` for one `netsh interface show interface` table row.
///
/// The state phrase is found wherever it sits, so a multi-word admin column
/// does not shift the name. A phrase with no type token and name after it is
/// ignored, so an adapter named `Connected` is not itself a link state. When
/// no phrase fits, the English column shape applies and the link is down:
/// one admin token, one state token, one type token, then the name.
pub(super) fn interface_show_row(tokens: &[&str]) -> Option<(String, bool)> {
    if let Some((up, start, len)) = find_link_phrase(tokens, 1) {
        let name_at = start + len + 1;
        if name_at < tokens.len() {
            let name = tokens[name_at..].join(" ");
            if !name.is_empty() {
                return Some((name, up));
            }
        }
    }
    if tokens.len() < 4 {
        return None;
    }
    let name = tokens[3..].join(" ");
    if name.is_empty() {
        None
    } else {
        Some((name, false))
    }
}

/// `Some(true)` / `Some(false)` when `line` contains an exact link phrase.
pub(super) fn line_link_up(line: &str) -> Option<bool> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    find_link_phrase(&tokens, 0).map(|(up, _, _)| up)
}

fn token_is_dhcp(token: &str) -> bool {
    token_key(token) == "dhcp"
}

fn token_is_static(token: &str) -> bool {
    let key = token_key(token);
    if key.is_empty() {
        return false;
    }
    DNS_STATIC
        .iter()
        .any(|marker| key == *marker || (!marker.is_ascii() && key.starts_with(marker)))
}

/// DNS source declared by one `show dnsservers` line.
///
/// Static wins when the same line has both tokens. Callers keep the first
/// line that returns `Some`, so a later DHCP mention cannot relabel a
/// static interface.
pub(super) fn dns_source_on_line(line: &str) -> Option<DnsSource> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let mut dhcp = false;
    let mut static_dns = false;
    for token in tokens {
        if token_is_dhcp(token) {
            dhcp = true;
        }
        if token_is_static(token) {
            static_dns = true;
        }
    }
    if static_dns {
        Some(DnsSource::Static)
    } else if dhcp {
        Some(DnsSource::Dhcp)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every phrase in both tables must match itself, so a typo or a wrong
    /// word count cannot slip through untested.
    #[test]
    fn every_listed_phrase_matches_its_own_row() {
        for phrase in LINK_UP {
            let line = phrase.join(" ");
            assert_eq!(line_link_up(&line), Some(true), "{line}");
        }
        for phrase in LINK_DOWN {
            let line = phrase.join(" ");
            assert_eq!(line_link_up(&line), Some(false), "{line}");
        }
    }

    /// A down phrase must win over an up phrase of the same length, which is
    /// what keeps `nicht verbunden` from reading as `verbunden`.
    #[test]
    fn a_longer_down_phrase_beats_an_up_phrase_inside_it() {
        assert_eq!(line_link_up("nicht verbunden"), Some(false));
        assert_eq!(line_link_up("niet verbonden"), Some(false));
    }

    /// The added Western European and Greek sets parse in the two `netsh`
    /// commands that report link state.
    #[test]
    fn additional_languages_parse_in_both_commands() {
        assert_eq!(
            interface_show_row(&["Włączono", "podłączono", "Dedykowane", "Wi-Fi"]),
            Some(("Wi-Fi".to_string(), true))
        );
        assert_eq!(
            interface_show_row(&["Povoleno", "odpojeno", "Vyhrazeno", "Ethernet"]),
            Some(("Ethernet".to_string(), false))
        );
        assert_eq!(line_link_up("συνδεδεμένο"), Some(true));
        assert_eq!(line_link_up("αποσυνδεδεμένο"), Some(false));
    }

    /// A static DNS server is recognised in each added language.
    #[test]
    fn static_dns_markers_cover_the_added_languages() {
        for line in [
            "Statically Configured DNS Servers: 1.1.1.1",
            "Statycznie skonfigurowane serwery DNS: 1.1.1.1",
            "Staticky nakonfigurované servery DNS: 1.1.1.1",
            "Statisch geconfigureerde DNS-servers: 1.1.1.1",
        ] {
            assert_eq!(dns_source_on_line(line), Some(DnsSource::Static), "{line}");
        }
    }

    /// An unrelated word is not a link state, and a static marker is not a
    /// prefix match on a longer ASCII word.
    #[test]
    fn unrelated_words_do_not_match() {
        assert_eq!(line_link_up("statistical"), None);
        assert_eq!(line_link_up("connectedly"), None);
        assert_eq!(dns_source_on_line("statistical"), None);
    }
}
