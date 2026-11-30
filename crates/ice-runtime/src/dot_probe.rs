// SPDX-License-Identifier: GPL-3.0-or-later

//! Pick public DNS-over-TLS resolvers before TUN rewrites system DNS.
//!
//! The probe dials through [`ice_subscription::TlsSession`], before the elevated
//! core installs routes, so it follows the physical default route and ignores
//! an HTTP proxy. Each handshake record stays inside the one-second deadline.
//! Candidates are queried in parallel. Preference order, not speed, decides
//! the pair. A successful pair is cached for this process. A probe that cannot
//! start leaves the Cloudflare and Quad9 fallback in place. A probe that runs
//! and gets no answer fails TUN start.

#[cfg(test)]
use std::cell::Cell;
#[cfg(not(test))]
use std::sync::Mutex;
#[cfg(not(test))]
use std::time::{Duration, Instant};

#[cfg(not(test))]
use ice_config::DotResolver;
use ice_config::{select_dot_resolvers, AppError, ErrorCode, SelectedDot, DOT_CANDIDATES};
#[cfg(not(test))]
use ice_subscription::{TlsDialError, TlsSession};

/// Wall-clock budget for every candidate. They run together.
#[cfg(not(test))]
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);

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
    Reached,
    Unreachable,
    CouldNotProbe,
}

#[cfg(not(test))]
static CACHED: Mutex<Option<SelectedDot>> = Mutex::new(None);

/// Resolvers for a Windows config build. A failed probe keeps the fallback
/// pair so system-proxy mode still starts.
pub(crate) fn dot_resolvers_for_config() -> SelectedDot {
    match current_status() {
        DotProbeStatus::Reached(selected) => selected,
        DotProbeStatus::Unavailable | DotProbeStatus::NoneReached => SelectedDot::fallback(),
    }
}

/// Resolvers for a TUN transition. [`DotProbeStatus::NoneReached`] is an error
/// and nothing on the system has been changed yet.
pub(crate) fn dot_resolvers_for_tun() -> Result<SelectedDot, AppError> {
    match current_status() {
        DotProbeStatus::Reached(selected) => Ok(selected),
        DotProbeStatus::Unavailable => Ok(SelectedDot::fallback()),
        DotProbeStatus::NoneReached => Err(AppError::new(
            ErrorCode::TunApplyFailed,
            "no public DNS resolver answered a DNS-over-TLS query; TUN was not started",
        )),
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
    if let Some(cached) = CACHED.lock().ok().and_then(|guard| *guard) {
        return DotProbeStatus::Reached(cached);
    }
    let status = probe_dot_resolvers();
    if let DotProbeStatus::Reached(selected) = status {
        if let Ok(mut guard) = CACHED.lock() {
            *guard = Some(selected);
        }
        tracing::info!(
            primary = selected.primary.address,
            secondary = selected.secondary.map(|resolver| resolver.address),
            "selected DNS-over-TLS resolvers"
        );
    }
    status
}

#[cfg(not(test))]
fn probe_dot_resolvers() -> DotProbeStatus {
    if let Err(err) = TlsSession::backend_ready() {
        tracing::warn!(error = %err, "DNS-over-TLS probe cannot start; using the fallback resolvers");
        return DotProbeStatus::Unavailable;
    }
    let mut attempts = [Attempt::CouldNotProbe; DOT_CANDIDATES.len()];
    std::thread::scope(|scope| {
        let mut joins = Vec::with_capacity(DOT_CANDIDATES.len());
        for (index, resolver) in DOT_CANDIDATES.iter().copied().enumerate() {
            joins.push(scope.spawn(move || (index, probe_one(resolver))));
        }
        for join in joins {
            if let Ok((index, attempt)) = join.join() {
                attempts[index] = attempt;
            }
        }
    });
    interpret_attempts(&attempts)
}

fn interpret_attempts(attempts: &[Attempt]) -> DotProbeStatus {
    let mut reached = vec![false; DOT_CANDIDATES.len()];
    let mut saw_unreachable = false;
    for (index, attempt) in attempts.iter().enumerate() {
        match attempt {
            Attempt::Reached => {
                if index < reached.len() {
                    reached[index] = true;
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
fn probe_one(resolver: DotResolver) -> Attempt {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    match probe_one_deadline(resolver, deadline) {
        Ok(()) => Attempt::Reached,
        Err(ProbeError::Local) => Attempt::CouldNotProbe,
        Err(ProbeError::Remote) => Attempt::Unreachable,
    }
}

#[cfg(not(test))]
enum ProbeError {
    Local,
    Remote,
}

#[cfg(not(test))]
fn probe_one_deadline(resolver: DotResolver, deadline: Instant) -> Result<(), ProbeError> {
    let address: std::net::IpAddr = resolver.address.parse().map_err(|_| ProbeError::Local)?;
    let mut session =
        TlsSession::connect(resolver.server_name, address, 853, deadline).map_err(classify_dial)?;
    let query = dns_query_a(0x1B0C, "example.com");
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
    if dns_response_ok(&message) {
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

/// A DNS query for `name` type A, framed with the TCP length prefix.
fn dns_query_a(id: u16, name: &str) -> Vec<u8> {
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
    let mut framed = Vec::with_capacity(message.len() + 2);
    framed.extend_from_slice(&(message.len() as u16).to_be_bytes());
    framed.extend_from_slice(&message);
    framed
}

fn dns_response_ok(message: &[u8]) -> bool {
    if message.len() < 12 {
        return false;
    }
    let flags = u16::from_be_bytes([message[2], message[3]]);
    let qr = flags & 0x8000 != 0;
    let rcode = flags & 0x000F;
    qr && (rcode == 0 || rcode == 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_order_beats_a_later_success() {
        let status = interpret_attempts(&[
            Attempt::Unreachable,
            Attempt::Unreachable,
            Attempt::Reached,
            Attempt::Reached,
            Attempt::Reached,
        ]);
        let DotProbeStatus::Reached(selected) = status else {
            panic!("expected a pair");
        };
        assert_eq!(selected.addresses(), vec!["8.8.8.8", "94.140.14.14"]);
    }

    #[test]
    fn every_candidate_unreachable_fails_the_probe() {
        let status = interpret_attempts(&[Attempt::Unreachable; 5]);
        assert_eq!(status, DotProbeStatus::NoneReached);
    }

    #[test]
    fn a_probe_that_cannot_start_is_unavailable() {
        let status = interpret_attempts(&[Attempt::CouldNotProbe; 5]);
        assert_eq!(status, DotProbeStatus::Unavailable);
    }

    #[test]
    fn a_response_must_be_a_real_answer() {
        assert!(dns_response_ok(&[
            0x1B, 0x0C, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0
        ]));
        assert!(!dns_response_ok(&[
            0x1B, 0x0C, 0x81, 0x82, 0, 1, 0, 0, 0, 0, 0, 0
        ]));
        assert!(!dns_response_ok(&[0, 1, 0, 0]));
    }

    #[test]
    fn the_query_asks_for_example_com_a() {
        let framed = dns_query_a(0x1B0C, "example.com");
        let message = &framed[2..];
        assert_eq!(&message[..2], &0x1B0Cu16.to_be_bytes());
        assert_eq!(&message[12..], b"\x07example\x03com\x00\x00\x01\x00\x01");
    }

    #[test]
    fn tun_selection_fails_closed_when_nothing_answers() {
        let _guard = TestDotProbe::set(DotProbeStatus::NoneReached);
        let err = dot_resolvers_for_tun().expect_err("tun must not start");
        assert!(err.message.contains("DNS-over-TLS"));
    }

    #[test]
    fn config_selection_keeps_the_fallback_when_the_probe_cannot_start() {
        let _guard = TestDotProbe::set(DotProbeStatus::Unavailable);
        assert_eq!(dot_resolvers_for_config(), SelectedDot::fallback());
        assert_eq!(
            dot_resolvers_for_tun().expect("fallback").addresses(),
            vec!["1.1.1.1", "9.9.9.9"]
        );
    }
}
