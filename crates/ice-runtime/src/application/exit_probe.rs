// SPDX-License-Identifier: GPL-3.0-or-later

//! Public exit IP of the current route, measured through the mixed inbound.
//!
//! The configured server address is often a hostname, and it is not the
//! address a destination sees. This probe sends one HTTPS request through the
//! local proxy to Cloudflare's trace endpoint and reads the IP and country
//! from the far end. Status reads only consult the cache; the request runs on
//! a background thread. See `docs/architecture.md` (Trust boundaries) and the
//! `probe_exit_ip` setting.

use std::io::Read;
use std::net::IpAddr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const FRESH: Duration = Duration::from_secs(30);
const RETRY_AFTER_MISS: Duration = Duration::from_secs(15);
const TRACE_URL: &str = "https://www.cloudflare.com/cdn-cgi/trace";

/// One successful trace. `country` is absent when Cloudflare reports an
/// unknown location or a value that is not an ISO alpha-2 code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExitSample {
    pub ip: String,
    pub country: Option<String>,
}

struct Cache {
    generation: u64,
    key: String,
    fetched_at: Instant,
    sample: Option<ExitSample>,
    inflight_key: Option<String>,
}

impl Cache {
    fn empty() -> Self {
        Self {
            generation: 0,
            key: String::new(),
            fetched_at: Instant::now(),
            sample: None,
            inflight_key: None,
        }
    }
}

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Cache::empty()))
}

fn lock() -> std::sync::MutexGuard<'static, Cache> {
    cache().lock().unwrap_or_else(|err| err.into_inner())
}

/// Drop a sample from a core that is no longer running (and the origin
/// sample with it, so a later run measures again).
pub(crate) fn clear() {
    let mut slot = lock();
    let generation = slot.generation.wrapping_add(1);
    *slot = Cache::empty();
    slot.generation = generation;
    drop(slot);
    let mut origin = origin_lock();
    origin.generation = origin.generation.wrapping_add(1);
    origin.fetched_at = None;
    origin.sample = None;
    origin.inflight = false;
    origin.consecutive_misses = 0;
}

/// How long a measured origin is reused. It does not depend on the node, only
/// on the user's own network, so it is refreshed far less often.
const ORIGIN_FRESH: Duration = Duration::from_secs(300);

/// Back off repeated origin probe failures (`15s -> 30s -> 60s -> 120s ->
/// 240s -> 300s`) so a network where direct Cloudflare access is blocked does
/// not spawn a blocking thread every 15 seconds for the whole session.
fn origin_retry_ttl(consecutive_misses: u32) -> Duration {
    let shift = consecutive_misses.saturating_sub(1).min(5);
    RETRY_AFTER_MISS
        .saturating_mul(1u32 << shift)
        .min(ORIGIN_FRESH)
}

struct OriginCache {
    generation: u64,
    fetched_at: Option<Instant>,
    sample: Option<ExitSample>,
    inflight: bool,
    consecutive_misses: u32,
}

fn origin_lock() -> std::sync::MutexGuard<'static, OriginCache> {
    static ORIGIN: OnceLock<Mutex<OriginCache>> = OnceLock::new();
    ORIGIN
        .get_or_init(|| {
            Mutex::new(OriginCache {
                generation: 0,
                fetched_at: None,
                sample: None,
                inflight: false,
                consecutive_misses: 0,
            })
        })
        .lock()
        .unwrap_or_else(|err| err.into_inner())
}

fn origin_ttl(slot: &OriginCache) -> Duration {
    if slot.consecutive_misses > 0 {
        origin_retry_ttl(slot.consecutive_misses)
    } else if slot.sample.is_some() {
        ORIGIN_FRESH
    } else {
        origin_retry_ttl(0)
    }
}

fn record_origin_result(slot: &mut OriginCache, sample: Option<ExitSample>, now: Instant) {
    slot.inflight = false;
    slot.fetched_at = Some(now);
    if let Some(sample) = sample {
        slot.consecutive_misses = 0;
        slot.sample = Some(sample);
    } else {
        // Keep the last measured origin on a transient refresh failure so the
        // landing map does not flash back to a local guess; `origin_ttl` still
        // retries with backoff, and `clear()` drops the cache on stop/opt-out.
        slot.consecutive_misses = slot.consecutive_misses.saturating_add(1);
    }
}

/// The user's own public IP and country: the same trace, sent without the
/// local proxy. In system-proxy mode the app's own requests do not use the
/// system proxy; under TUN they are captured, but the reserved
/// `process_name` bypass (`ice-box` / `ice-box.exe`, `docs/tun.md`) routes
/// them to `direct`, so the far end still sees the real origin. Same
/// cache-and-background shape as [`observe`], with exponential backoff on
/// repeated failures.
pub(crate) fn observe_origin() -> Option<ExitSample> {
    let mut slot = origin_lock();
    let current = slot.sample.clone();
    let ttl = origin_ttl(&slot);
    let fresh = slot.fetched_at.is_some_and(|at| at.elapsed() < ttl);
    if fresh || slot.inflight {
        return current;
    }
    slot.inflight = true;
    let generation = slot.generation;
    drop(slot);
    let spawned = std::thread::Builder::new()
        .name("origin-probe".into())
        .spawn(move || {
            let sample = fetch_origin();
            let mut slot = origin_lock();
            if slot.generation != generation {
                return;
            }
            record_origin_result(&mut slot, sample, Instant::now());
        });
    if spawned.is_err() {
        let mut slot = origin_lock();
        if slot.generation == generation {
            slot.inflight = false;
        }
    }
    current
}

fn fetch_origin() -> Option<ExitSample> {
    // No proxy on the agent: ureq does not read the system / env proxy unless
    // asked to, so this dials Cloudflare directly.
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(5))
        .timeout_write(Duration::from_secs(5))
        .max_idle_connections(0)
        .build();
    read_limited(&agent, TRACE_URL).and_then(|body| parse_trace(&body))
}

/// What [`observe`] can say without waiting for the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExitObservation {
    /// No sample yet, and a request is in flight or has not finished.
    Probing,
    /// The last request for this key finished without an address.
    Down,
    /// A sample is available. A refresh may still be in flight.
    Up(ExitSample),
}

fn observation(sample: Option<ExitSample>, inflight: bool, settled_miss: bool) -> ExitObservation {
    match sample {
        Some(sample) => ExitObservation::Up(sample),
        None if inflight || !settled_miss => ExitObservation::Probing,
        None => ExitObservation::Down,
    }
}

struct CachedProbe {
    current: Option<ExitSample>,
    fresh: bool,
    inflight: bool,
    settled_miss: bool,
}

/// What the cache can answer without starting a request.
///
/// A miss counts only after a completed attempt for this key. An empty cache
/// and a switch to another outbound are not misses.
fn cached_probe(slot: &Cache, key: &str) -> CachedProbe {
    let same = slot.key == key;
    let age = slot.fetched_at.elapsed();
    CachedProbe {
        current: if same { slot.sample.clone() } else { None },
        fresh: same
            && if slot.sample.is_some() {
                age < FRESH
            } else {
                age < RETRY_AFTER_MISS
            },
        inflight: slot.inflight_key.as_deref() == Some(key),
        settled_miss: same && slot.sample.is_none() && slot.inflight_key.is_none(),
    }
}

/// Cached exit for `key`. Starts a probe when the sample is missing or stale.
/// Returns immediately; the first sample appears on a later status read.
pub(crate) fn observe(key: &str, proxy_url: &str) -> ExitObservation {
    let mut slot = lock();
    let cached = cached_probe(&slot, key);
    if cached.fresh || cached.inflight {
        return observation(cached.current, cached.inflight, cached.settled_miss);
    }
    let current = cached.current;
    let generation = slot.generation;
    slot.inflight_key = Some(key.to_string());
    let probe_key = key.to_string();
    let proxy_url = proxy_url.to_string();
    drop(slot);
    let spawned = std::thread::Builder::new()
        .name("exit-probe".into())
        .spawn(move || {
            let sample = fetch_exit(&proxy_url);
            let mut slot = lock();
            if slot.generation != generation
                || slot.inflight_key.as_deref() != Some(probe_key.as_str())
            {
                return;
            }
            slot.inflight_key = None;
            slot.key = probe_key;
            slot.fetched_at = Instant::now();
            slot.sample = sample;
        });
    if spawned.is_err() {
        let mut slot = lock();
        if slot.inflight_key.as_deref() == Some(key) {
            slot.inflight_key = None;
        }
        // The attempt never started. The next status read tries again.
        return observation(current, true, false);
    }
    observation(current, true, false)
}

fn fetch_exit(proxy_url: &str) -> Option<ExitSample> {
    let proxy = ureq::Proxy::new(proxy_url).ok()?;
    let agent = ureq::AgentBuilder::new()
        .proxy(proxy)
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(5))
        .timeout_write(Duration::from_secs(5))
        .max_idle_connections(0)
        .build();
    read_limited(&agent, TRACE_URL).and_then(|body| parse_trace(&body))
}

fn read_limited(agent: &ureq::Agent, url: &str) -> Option<String> {
    let response = agent.get(url).call().ok()?;
    let mut body = String::new();
    response
        .into_reader()
        .take(4096)
        .read_to_string(&mut body)
        .ok()?;
    Some(body)
}

fn parse_trace(body: &str) -> Option<ExitSample> {
    let mut ip = None;
    let mut country = None;
    for line in body.lines() {
        if let Some(value) = line.strip_prefix("ip=") {
            let value = value.trim();
            if value.parse::<IpAddr>().is_ok() {
                ip = Some(value.to_string());
            }
        } else if let Some(value) = line.strip_prefix("loc=") {
            country = country_code(value);
        }
    }
    ip.map(|ip| ExitSample { ip, country })
}

/// Cloudflare's `loc` is an ISO 3166-1 alpha-2 country, or `XX` when unknown.
/// Tor (`T1`) and anything else that is not two letters is not a flag.
fn country_code(raw: &str) -> Option<String> {
    let value = raw.trim();
    let bytes = value.as_bytes();
    if bytes.len() != 2 || !bytes.iter().all(|byte| byte.is_ascii_alphabetic()) {
        return None;
    }
    let code = value.to_ascii_uppercase();
    if code == "XX" {
        return None;
    }
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::{fetch_exit, parse_trace};

    #[test]
    fn trace_yields_the_observed_ip_and_country() {
        let body = "ip=1.36.1.1\nloc=hk\ncolo=HKG\n";
        let sample = parse_trace(body).expect("sample");
        assert_eq!(sample.ip, "1.36.1.1");
        assert_eq!(sample.country.as_deref(), Some("HK"));
    }

    #[test]
    fn trace_drops_a_country_that_has_no_flag() {
        let unknown = parse_trace("ip=1.36.1.1\nloc=XX\n").expect("ip");
        assert_eq!(unknown.country, None);
        let tor = parse_trace("ip=1.36.1.1\nloc=T1\n").expect("ip");
        assert_eq!(tor.country, None);
        let colo = parse_trace("ip=1.36.1.1\nloc=HKG\n").expect("ip");
        assert_eq!(colo.country, None);
        assert!(parse_trace("loc=HK\ncolo=HKG\n").is_none());
    }

    #[test]
    fn a_closed_proxy_does_not_invent_an_address() {
        assert!(fetch_exit("http://127.0.0.1:1").is_none());
    }

    #[test]
    fn a_settled_miss_is_down_and_an_inflight_read_stays_probing() {
        use super::{cached_probe, observation, Cache, ExitObservation, ExitSample};

        let sample = ExitSample {
            ip: "1.1.1.1".into(),
            country: Some("US".into()),
        };
        assert!(matches!(
            observation(Some(sample.clone()), true, false),
            ExitObservation::Up(seen) if seen == sample
        ));
        assert!(matches!(
            observation(None, true, true),
            ExitObservation::Probing
        ));
        assert!(matches!(
            observation(None, false, false),
            ExitObservation::Probing
        ));
        assert!(matches!(
            observation(None, false, true),
            ExitObservation::Down
        ));

        // Local cache: the process-global one is shared with parallel tests.
        let mut slot = Cache::empty();
        slot.key = "node".into();
        slot.fetched_at = std::time::Instant::now();
        let cached = cached_probe(&slot, "node");
        assert!(cached.fresh && !cached.inflight);
        assert!(matches!(
            observation(cached.current, cached.inflight, cached.settled_miss),
            ExitObservation::Down
        ));

        slot.inflight_key = Some("node".into());
        let cached = cached_probe(&slot, "node");
        assert!(matches!(
            observation(cached.current, cached.inflight, cached.settled_miss),
            ExitObservation::Probing
        ));

        slot.sample = Some(sample.clone());
        let cached = cached_probe(&slot, "node");
        match observation(cached.current, cached.inflight, cached.settled_miss) {
            ExitObservation::Up(seen) => assert_eq!(seen, sample),
            other => panic!("expected the cached exit, got {other:?}"),
        }
    }

    #[test]
    fn origin_retry_backoff_doubles_and_caps_at_origin_fresh() {
        use super::{origin_retry_ttl, ORIGIN_FRESH, RETRY_AFTER_MISS};

        assert_eq!(origin_retry_ttl(0), RETRY_AFTER_MISS);
        assert_eq!(origin_retry_ttl(1), RETRY_AFTER_MISS);
        assert_eq!(origin_retry_ttl(2), RETRY_AFTER_MISS * 2);
        assert_eq!(origin_retry_ttl(3), RETRY_AFTER_MISS * 4);
        assert_eq!(origin_retry_ttl(4), RETRY_AFTER_MISS * 8);
        assert_eq!(origin_retry_ttl(5), RETRY_AFTER_MISS * 16);
        assert_eq!(origin_retry_ttl(6), ORIGIN_FRESH);
        assert_eq!(origin_retry_ttl(99), ORIGIN_FRESH);
    }

    #[test]
    fn clear_drops_origin_cache_and_resets_backoff() {
        use super::{clear, origin_lock, ExitSample};
        use std::time::Instant;

        let before_gen = {
            let mut slot = origin_lock();
            slot.sample = Some(ExitSample {
                ip: "198.51.100.7".into(),
                country: Some("CN".into()),
            });
            slot.fetched_at = Some(Instant::now());
            slot.inflight = true;
            slot.consecutive_misses = 4;
            slot.generation
        };
        clear();
        let slot = origin_lock();
        assert_eq!(slot.generation, before_gen.wrapping_add(1));
        assert!(slot.sample.is_none());
        assert!(slot.fetched_at.is_none());
        assert!(!slot.inflight);
        assert_eq!(slot.consecutive_misses, 0);
    }

    #[test]
    fn transient_origin_miss_retains_last_sample_and_backs_off() {
        use super::{
            origin_ttl, record_origin_result, ExitSample, OriginCache, ORIGIN_FRESH,
            RETRY_AFTER_MISS,
        };
        use std::time::Instant;

        let mut slot = OriginCache {
            generation: 0,
            fetched_at: None,
            sample: None,
            inflight: true,
            consecutive_misses: 0,
        };
        let initial = ExitSample {
            ip: "198.51.100.7".into(),
            country: Some("CN".into()),
        };
        record_origin_result(&mut slot, Some(initial.clone()), Instant::now());
        assert_eq!(slot.sample.as_ref(), Some(&initial));
        assert_eq!(slot.consecutive_misses, 0);
        assert_eq!(origin_ttl(&slot), ORIGIN_FRESH);

        // Transient refresh failure keeps the previous sample while retrying with backoff.
        slot.inflight = true;
        record_origin_result(&mut slot, None, Instant::now());
        assert!(!slot.inflight);
        assert_eq!(slot.sample.as_ref(), Some(&initial));
        assert_eq!(slot.consecutive_misses, 1);
        assert_eq!(origin_ttl(&slot), RETRY_AFTER_MISS);

        record_origin_result(&mut slot, None, Instant::now());
        assert_eq!(slot.sample.as_ref(), Some(&initial));
        assert_eq!(slot.consecutive_misses, 2);
        assert_eq!(origin_ttl(&slot), RETRY_AFTER_MISS * 2);

        // Next success updates the sample and resets backoff.
        let refreshed = ExitSample {
            ip: "198.51.100.9".into(),
            country: Some("JP".into()),
        };
        record_origin_result(&mut slot, Some(refreshed.clone()), Instant::now());
        assert_eq!(slot.sample.as_ref(), Some(&refreshed));
        assert_eq!(slot.consecutive_misses, 0);
        assert_eq!(origin_ttl(&slot), ORIGIN_FRESH);
    }
}
