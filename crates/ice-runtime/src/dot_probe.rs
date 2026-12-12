// SPDX-License-Identifier: GPL-3.0-or-later

//! Pick public resolvers before TUN rewrites system DNS.
//!
//! The probe dials through [`ice_subscription::TlsSession`] for DNS-over-TLS,
//! and through a plain UDP socket when TLS does not return a genuine answer.
//! It runs before the elevated core installs routes, so it follows the physical
//! default route and ignores an HTTP proxy. Each attempt stays inside the
//! one-second deadline. Candidates are queried in parallel. Preference order,
//! not speed, decides the pair. A genuine answer for `dns.google` is required;
//! a forged address does not count. A successful pair is cached for this
//! process. A probe that cannot start leaves the Cloudflare and Quad9 fallback
//! in place. A probe that runs and gets no genuine answer keeps TUN up and
//! sends hijacked queries out through the proxy.

#[cfg(test)]
use std::cell::Cell;
#[cfg(not(test))]
use std::sync::Mutex;
#[cfg(not(test))]
use std::time::{Duration, Instant};

#[cfg(not(test))]
use ice_config::DotResolver;
use ice_config::{select_dot_resolvers, ResolverDial, SelectedDot, TunDnsPlan, DOT_CANDIDATES};
#[cfg(not(test))]
use ice_subscription::{TlsDialError, TlsSession};

/// Wall-clock budget for every candidate. They run together.
#[cfg(not(test))]
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
/// Maximum age of a cached DoT resolver pair before re-probing.
#[cfg(not(test))]
const CACHE_TTL: Duration = Duration::from_secs(10 * 60);

/// Outcome of one process-wide probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DotProbeStatus {
    /// At least one candidate answered.
    Reached(SelectedDot),
    /// The probe could not start. Callers keep [`SelectedDot::fallback`].
    Unavailable,
    /// Every candidate was queried and none answered.
    NoneReached,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attempt {
    Reached(ResolverDial),
    Unreachable,
    CouldNotProbe,
}

/// `dns.google` A records published by Google Public DNS.
const GOOGLE_PUBLIC_DNS_A: [[u8; 4]; 2] = [[8, 8, 8, 8], [8, 8, 4, 4]];

#[cfg(not(test))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(test))]
static CACHED: Mutex<Option<(DotProbeStatus, Instant)>> = Mutex::new(None);
#[cfg(not(test))]
static CACHE_GEN: AtomicU64 = AtomicU64::new(0);

/// Clear the cached DoT resolver pair (called on wake/network change or TUN stop).
pub(crate) fn invalidate_cache() {
    #[cfg(not(test))]
    {
        CACHE_GEN.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut guard) = CACHED.lock() {
            *guard = None;
        }
    }
}

/// Resolvers for a Windows config build. A failed probe keeps the fallback
/// pair so system-proxy mode still starts.
pub(crate) fn dot_resolvers_for_config() -> SelectedDot {
    match current_status() {
        DotProbeStatus::Reached(selected) => selected,
        DotProbeStatus::Unavailable | DotProbeStatus::NoneReached => SelectedDot::fallback(),
    }
}

/// Resolvers for a TUN transition.
///
/// [`DotProbeStatus::NoneReached`] still starts TUN. Hijacked queries then use
/// the proxy, because no physical resolver returned a genuine answer.
pub(crate) fn dot_resolvers_for_tun() -> TunDnsPlan {
    match current_status() {
        DotProbeStatus::Reached(selected) => TunDnsPlan::Direct(selected),
        DotProbeStatus::Unavailable => TunDnsPlan::Direct(SelectedDot::fallback()),
        DotProbeStatus::NoneReached => TunDnsPlan::ViaProxy {
            bootstrap: Vec::new(),
        },
    }
}

fn current_status() -> DotProbeStatus {
    #[cfg(test)]
    {
        TEST_STATUS.with(|slot| slot.get().unwrap_or(DotProbeStatus::Unavailable))
    }
    #[cfg(not(test))]
    {
        probe_and_cache()
    }
}

#[cfg(test)]
thread_local! {
    static TEST_STATUS: Cell<Option<DotProbeStatus>> = const { Cell::new(None) };
}

/// Install a probe result for the current test and restore it on drop.
/// Library tests otherwise skip the network and use the fallback pair.
#[cfg(test)]
pub(crate) struct TestDotProbe {
    previous: Option<DotProbeStatus>,
}

#[cfg(test)]
impl TestDotProbe {
    pub(crate) fn set(status: DotProbeStatus) -> Self {
        let previous = TEST_STATUS.with(|slot| slot.replace(Some(status)));
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for TestDotProbe {
    fn drop(&mut self) {
        let previous = self.previous;
        TEST_STATUS.with(|slot| slot.set(previous));
    }
}

#[cfg(not(test))]
fn probe_and_cache() -> DotProbeStatus {
    if let Some((cached, at)) = CACHED.lock().ok().and_then(|guard| *guard) {
        if at.elapsed() < CACHE_TTL {
            return cached;
        }
    }
    let gen_before = CACHE_GEN.load(Ordering::SeqCst);
    let status = probe_dot_resolvers();
    match status {
        DotProbeStatus::Reached(selected) => {
            store_cache(status, gen_before);
            tracing::info!(
                primary = selected.primary.address,
                primary_dial = ?selected.primary_dial,
                secondary = selected.secondary.map(|resolver| resolver.address),
                "selected public DNS resolvers"
            );
        }
        DotProbeStatus::NoneReached => {
            store_cache(status, gen_before);
            tracing::info!(
                "no public DNS resolver returned a genuine answer; TUN DNS will use the proxy"
            );
        }
        DotProbeStatus::Unavailable => {}
    }
    status
}

#[cfg(not(test))]
fn store_cache(status: DotProbeStatus, gen_before: u64) {
    if CACHE_GEN.load(Ordering::SeqCst) != gen_before {
        return;
    }
    if let Ok(mut guard) = CACHED.lock() {
        if CACHE_GEN.load(Ordering::SeqCst) == gen_before {
            *guard = Some((status, Instant::now()));
        }
    }
}

/// Returns `Some(SelectedDot)` as soon as the preference-ordered top-2 pair is
/// guaranteed: two candidates reached and every earlier candidate is decided.
fn early_winner(attempts: &[Option<Attempt>]) -> Option<SelectedDot> {
    let mut reached_count = 0usize;
    let mut reached_flags = [None; DOT_CANDIDATES.len()];
    for (idx, slot) in attempts.iter().enumerate() {
        match slot {
            None => return None,
            Some(Attempt::Reached(dial)) => {
                reached_flags[idx] = Some(*dial);
                reached_count += 1;
                if reached_count == 2 {
                    return select_dot_resolvers(&reached_flags);
                }
            }
            Some(Attempt::Unreachable | Attempt::CouldNotProbe) => {}
        }
    }
    None
}

#[cfg(not(test))]
fn probe_dot_resolvers() -> DotProbeStatus {
    let tls_ready = match TlsSession::backend_ready() {
        Ok(()) => true,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "DNS-over-TLS probe cannot start; checking plain DNS instead"
            );
            false
        }
    };
    let (tx, rx) = std::sync::mpsc::channel();
    for (index, resolver) in DOT_CANDIDATES.iter().copied().enumerate() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send((index, probe_one(resolver, tls_ready)));
        });
    }
    drop(tx);

    let mut settled: [Option<Attempt>; DOT_CANDIDATES.len()] = [None; DOT_CANDIDATES.len()];
    let mut received = 0usize;
    let deadline = Instant::now() + PROBE_TIMEOUT + Duration::from_millis(200);
    while received < DOT_CANDIDATES.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok((index, attempt)) => {
                if index < settled.len() {
                    settled[index] = Some(attempt);
                }
                received += 1;
                if let Some(selected) = early_winner(&settled) {
                    return DotProbeStatus::Reached(selected);
                }
            }
            Err(_) => break,
        }
    }
    let mut attempts = [Attempt::CouldNotProbe; DOT_CANDIDATES.len()];
    for (i, slot) in settled.iter().enumerate() {
        attempts[i] = slot.unwrap_or(Attempt::Unreachable);
    }
    interpret_attempts(&attempts)
}

fn interpret_attempts(attempts: &[Attempt]) -> DotProbeStatus {
    let mut reached = vec![None; DOT_CANDIDATES.len()];
    let mut saw_unreachable = false;
    for (index, attempt) in attempts.iter().enumerate() {
        match attempt {
            Attempt::Reached(dial) => {
                if index < reached.len() {
                    reached[index] = Some(*dial);
                }
            }
            Attempt::Unreachable => saw_unreachable = true,
            Attempt::CouldNotProbe => {}
        }
    }
    if let Some(selected) = select_dot_resolvers(&reached) {
        return DotProbeStatus::Reached(selected);
    }
    if saw_unreachable {
        DotProbeStatus::NoneReached
    } else {
        DotProbeStatus::Unavailable
    }
}

#[cfg(not(test))]
fn probe_one(resolver: DotResolver, tls_ready: bool) -> Attempt {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let (tx, rx) = std::sync::mpsc::channel();
    let expected = if tls_ready { 2 } else { 1 };
    if tls_ready {
        let tx_tls = tx.clone();
        let resolver_tls = resolver;
        std::thread::spawn(move || {
            let _ = tx_tls.send(probe_tls(resolver_tls, deadline).map(|()| ResolverDial::Tls));
        });
    }
    std::thread::spawn(move || {
        let _ = tx.send(probe_udp(resolver, deadline).map(|()| ResolverDial::Udp));
    });

    let mut tls_ok = false;
    let mut udp_ok = false;
    let mut local_failures = 0usize;
    let mut remote_failures = 0usize;
    let mut received = 0usize;
    while received < expected {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok(Ok(ResolverDial::Tls)) => tls_ok = true,
            Ok(Ok(ResolverDial::Udp)) => udp_ok = true,
            Ok(Err(ProbeError::Local)) => local_failures += 1,
            Ok(Err(ProbeError::Remote)) => remote_failures += 1,
            Err(_) => break,
        }
        received += 1;
        if tls_ok {
            return Attempt::Reached(ResolverDial::Tls);
        }
    }
    if udp_ok {
        return Attempt::Reached(ResolverDial::Udp);
    }
    if local_failures > 0 && remote_failures == 0 {
        Attempt::CouldNotProbe
    } else {
        Attempt::Unreachable
    }
}

#[cfg(not(test))]
enum ProbeError {
    Local,
    Remote,
}

#[cfg(not(test))]
fn probe_tls(resolver: DotResolver, deadline: Instant) -> Result<(), ProbeError> {
    let address: std::net::IpAddr = resolver.address.parse().map_err(|_| ProbeError::Local)?;
    let mut session =
        TlsSession::connect(resolver.server_name, address, 853, deadline).map_err(classify_dial)?;
    let query = dns_query_tcp(0x1B0C, "dns.google");
    session.write_all(&query, deadline).map_err(classify_dial)?;
    let mut length = [0u8; 2];
    session
        .read_exact(&mut length, deadline)
        .map_err(classify_dial)?;
    let size = u16::from_be_bytes(length) as usize;
    if !(12..=4096).contains(&size) {
        return Err(ProbeError::Remote);
    }
    let mut message = vec![0u8; size];
    session
        .read_exact(&mut message, deadline)
        .map_err(classify_dial)?;
    if dns_answer_is_google_public(&message) {
        Ok(())
    } else {
        Err(ProbeError::Remote)
    }
}

#[cfg(not(test))]
fn probe_udp(resolver: DotResolver, deadline: Instant) -> Result<(), ProbeError> {
    let address: std::net::IpAddr = resolver.address.parse().map_err(|_| ProbeError::Local)?;
    let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))
        .map_err(|_| ProbeError::Local)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(ProbeError::Remote);
    }
    socket
        .set_read_timeout(Some(remaining))
        .map_err(|_| ProbeError::Local)?;
    let query = dns_query_message(0x1B0D, "dns.google");
    socket
        .send_to(&query, (address, 53))
        .map_err(|_| ProbeError::Remote)?;
    let mut buffer = [0u8; 512];
    let (size, _) = socket
        .recv_from(&mut buffer)
        .map_err(|_| ProbeError::Remote)?;
    if dns_answer_is_google_public(&buffer[..size]) {
        Ok(())
    } else {
        Err(ProbeError::Remote)
    }
}

#[cfg(not(test))]
fn classify_dial(err: TlsDialError) -> ProbeError {
    match err {
        TlsDialError::Unavailable(_) | TlsDialError::Local(_) => ProbeError::Local,
        TlsDialError::Remote(_) => ProbeError::Remote,
    }
}

/// A DNS query for `name` type A, without the TCP length prefix.
fn dns_query_message(id: u16, name: &str) -> Vec<u8> {
    let mut message = Vec::with_capacity(64);
    message.extend_from_slice(&id.to_be_bytes());
    message.extend_from_slice(&0x0100u16.to_be_bytes());
    message.extend_from_slice(&1u16.to_be_bytes());
    message.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        let bytes = label.as_bytes();
        message.push(bytes.len() as u8);
        message.extend_from_slice(bytes);
    }
    message.push(0);
    message.extend_from_slice(&1u16.to_be_bytes());
    message.extend_from_slice(&1u16.to_be_bytes());
    message
}

/// [`dns_query_message`] framed with the TCP length prefix.
fn dns_query_tcp(id: u16, name: &str) -> Vec<u8> {
    let message = dns_query_message(id, name);
    let mut framed = Vec::with_capacity(message.len() + 2);
    framed.extend_from_slice(&(message.len() as u16).to_be_bytes());
    framed.extend_from_slice(&message);
    framed
}

/// `dns.google` answered with only the published Google Public DNS addresses.
fn dns_answer_is_google_public(message: &[u8]) -> bool {
    if message.len() < 12 {
        return false;
    }
    let flags = u16::from_be_bytes([message[2], message[3]]);
    let qr = flags & 0x8000 != 0;
    let rcode = flags & 0x000F;
    if !qr || rcode != 0 {
        return false;
    }
    let Some(records) = dns_a_records(message) else {
        return false;
    };
    !records.is_empty()
        && records
            .iter()
            .all(|address| GOOGLE_PUBLIC_DNS_A.contains(address))
}

/// A records in the answer section. `None` when the message is truncated.
fn dns_a_records(message: &[u8]) -> Option<Vec<[u8; 4]>> {
    if message.len() < 12 {
        return None;
    }
    let questions = u16::from_be_bytes([message[4], message[5]]) as usize;
    let answers = u16::from_be_bytes([message[6], message[7]]) as usize;
    let mut cursor = 12usize;
    for _ in 0..questions {
        cursor = skip_dns_name(message, cursor)?;
        cursor = cursor.checked_add(4)?;
        if cursor > message.len() {
            return None;
        }
    }
    let mut records = Vec::new();
    for _ in 0..answers {
        cursor = skip_dns_name(message, cursor)?;
        if cursor + 10 > message.len() {
            return None;
        }
        let record_type = u16::from_be_bytes([message[cursor], message[cursor + 1]]);
        let class = u16::from_be_bytes([message[cursor + 2], message[cursor + 3]]);
        let length = u16::from_be_bytes([message[cursor + 8], message[cursor + 9]]) as usize;
        cursor += 10;
        if cursor + length > message.len() {
            return None;
        }
        if record_type == 1 && class == 1 && length == 4 {
            let mut address = [0u8; 4];
            address.copy_from_slice(&message[cursor..cursor + 4]);
            records.push(address);
        }
        cursor += length;
    }
    Some(records)
}

fn skip_dns_name(message: &[u8], mut cursor: usize) -> Option<usize> {
    let mut hops = 0usize;
    loop {
        if cursor >= message.len() || hops > 16 {
            return None;
        }
        let length = message[cursor];
        if length == 0 {
            return Some(cursor + 1);
        }
        if length & 0xC0 == 0xC0 {
            if cursor + 1 >= message.len() {
                return None;
            }
            return Some(cursor + 2);
        }
        cursor = cursor.checked_add(1 + length as usize)?;
        hops += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_order_beats_a_later_success() {
        let status = interpret_attempts(&[
            Attempt::Unreachable,
            Attempt::Unreachable,
            Attempt::Reached(ResolverDial::Tls),
            Attempt::Reached(ResolverDial::Tls),
            Attempt::Reached(ResolverDial::Udp),
        ]);
        let DotProbeStatus::Reached(selected) = status else {
            panic!("expected a pair");
        };
        assert_eq!(selected.addresses(), vec!["8.8.8.8", "94.140.14.14"]);
    }

    #[test]
    fn every_candidate_unreachable_fails_the_probe() {
        let status = interpret_attempts(&[Attempt::Unreachable; DOT_CANDIDATES.len()]);
        assert_eq!(status, DotProbeStatus::NoneReached);
    }

    #[test]
    fn a_probe_that_cannot_start_is_unavailable() {
        let status = interpret_attempts(&[Attempt::CouldNotProbe; DOT_CANDIDATES.len()]);
        assert_eq!(status, DotProbeStatus::Unavailable);
    }

    fn dns_answer_with_a(addresses: &[[u8; 4]]) -> Vec<u8> {
        let mut message = Vec::new();
        message.extend_from_slice(&0x1B0Cu16.to_be_bytes());
        message.extend_from_slice(&0x8180u16.to_be_bytes());
        message.extend_from_slice(&1u16.to_be_bytes());
        message.extend_from_slice(&(addresses.len() as u16).to_be_bytes());
        message.extend_from_slice(&[0, 0, 0, 0]);
        message.extend_from_slice(b"\x03dns\x06google\x00\x00\x01\x00\x01");
        for address in addresses {
            message.extend_from_slice(&[0xC0, 0x0C]);
            message.extend_from_slice(&1u16.to_be_bytes());
            message.extend_from_slice(&1u16.to_be_bytes());
            message.extend_from_slice(&60u32.to_be_bytes());
            message.extend_from_slice(&4u16.to_be_bytes());
            message.extend_from_slice(address);
        }
        message
    }

    #[test]
    fn a_genuine_google_public_dns_answer_is_accepted() {
        let message = dns_answer_with_a(&[[8, 8, 8, 8], [8, 8, 4, 4]]);
        assert!(dns_answer_is_google_public(&message));
    }

    #[test]
    fn a_forged_or_incomplete_answer_is_rejected() {
        assert!(!dns_answer_is_google_public(&dns_answer_with_a(&[[
            31, 13, 92, 37,
        ]])));
        assert!(!dns_answer_is_google_public(&dns_answer_with_a(&[
            [8, 8, 8, 8],
            [31, 13, 83, 2],
        ])));
        assert!(!dns_answer_is_google_public(&[
            0x1B, 0x0C, 0x81, 0x80, 0, 1, 0, 0, 0, 0, 0, 0
        ]));
        assert!(!dns_answer_is_google_public(&[0, 1, 0, 0]));
    }

    #[test]
    fn the_query_asks_for_dns_google_a() {
        let framed = dns_query_tcp(0x1B0C, "dns.google");
        let message = &framed[2..];
        assert_eq!(&message[..2], &0x1B0Cu16.to_be_bytes());
        assert_eq!(&message[12..], b"\x03dns\x06google\x00\x00\x01\x00\x01");
    }

    #[test]
    fn tun_selection_uses_the_proxy_when_nothing_answers() {
        let _guard = TestDotProbe::set(DotProbeStatus::NoneReached);
        assert_eq!(
            dot_resolvers_for_tun(),
            TunDnsPlan::ViaProxy {
                bootstrap: Vec::new(),
            }
        );
    }

    #[test]
    fn config_selection_keeps_the_fallback_when_the_probe_cannot_start() {
        let _guard = TestDotProbe::set(DotProbeStatus::Unavailable);
        assert_eq!(dot_resolvers_for_config(), SelectedDot::fallback());
        assert_eq!(
            match dot_resolvers_for_tun() {
                TunDnsPlan::Direct(selected) => selected.addresses(),
                TunDnsPlan::ViaProxy { .. } => panic!("unavailable probe keeps the fallback"),
            },
            vec!["1.1.1.1", "9.9.9.9"]
        );
    }

    #[test]
    fn early_winner_waits_for_earlier_candidates_and_returns_as_soon_as_top_two_decide() {
        let mut attempts = [None; DOT_CANDIDATES.len()];
        attempts[2] = Some(Attempt::Reached(ResolverDial::Tls));
        attempts[3] = Some(Attempt::Reached(ResolverDial::Udp));
        assert_eq!(early_winner(&attempts), None);

        attempts[0] = Some(Attempt::Reached(ResolverDial::Tls));
        assert_eq!(early_winner(&attempts), None);

        attempts[1] = Some(Attempt::Reached(ResolverDial::Tls));
        let top_two = early_winner(&attempts).expect("top two settled");
        assert_eq!(top_two.addresses(), vec!["1.1.1.1", "9.9.9.9"]);

        let mut skipped_first = [None; DOT_CANDIDATES.len()];
        skipped_first[0] = Some(Attempt::Unreachable);
        skipped_first[1] = Some(Attempt::Reached(ResolverDial::Udp));
        skipped_first[2] = Some(Attempt::Reached(ResolverDial::Tls));
        let pair = early_winner(&skipped_first).expect("second and third settled");
        assert_eq!(pair.addresses(), vec!["9.9.9.9", "8.8.8.8"]);
    }
}
