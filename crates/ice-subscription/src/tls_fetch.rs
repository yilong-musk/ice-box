// SPDX-License-Identifier: GPL-3.0-or-later

//! Pinned TLS GET (connect to pre-resolved IP, SNI = original hostname).

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use rustls::pki_types::ServerName;
use rustls::ClientConfig;
use rustls_platform_verifier::ConfigVerifierExt;

use crate::error::SubscriptionError;
use crate::fetch::{fetch_time_left, sanitize_http_header_value, FETCH_TIMEOUT, MAX_BODY_BYTES};

/// Upper bound for status + headers when sizing the raw read buffer.
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;

const MAX_RAW_RESPONSE_BYTES: usize = MAX_BODY_BYTES.saturating_add(MAX_HTTP_HEADER_BYTES);

/// Socket timeout kinds (Unix reports `WouldBlock` for `set_read_timeout`).
fn is_socket_timeout(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// Apply one read/write timeout to the pinned socket.
fn set_io_timeout(
    sock: &TcpStream,
    timeout: Duration,
    log_url: &str,
    ip: IpAddr,
) -> Result<(), SubscriptionError> {
    sock.set_read_timeout(Some(timeout))
        .and_then(|()| sock.set_write_timeout(Some(timeout)))
        .map_err(|e| {
            SubscriptionError::FetchFailed(format!("GET {log_url} via {ip}: timeout: {e}"))
        })
}

/// Handshake exceeded [`FETCH_TIMEOUT`] without making progress.
fn handshake_timeout_error(log_url: &str, ip: IpAddr) -> SubscriptionError {
    SubscriptionError::FetchFailed(format!(
        "GET {log_url} via {ip}: handshake timed out after {}s",
        FETCH_TIMEOUT.as_secs()
    ))
}

enum HandshakeError {
    Deadline,
    Idle,
    Setup(String),
    Peer(String),
}

fn remaining(deadline: Instant) -> Result<Duration, HandshakeError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or(HandshakeError::Deadline)
}

fn set_deadline_timeout(sock: &TcpStream, timeout: Duration) -> Result<(), HandshakeError> {
    sock.set_read_timeout(Some(timeout))
        .and_then(|()| sock.set_write_timeout(Some(timeout)))
        .map_err(|err| HandshakeError::Setup(format!("timeout: {err}")))
}

/// Drive a TLS handshake one record at a time.
///
/// `rustls` `complete_io` keeps reading while the peer sends, so a handshake
/// that arrives in drips can outlive a single socket timeout. Each record
/// re-checks `deadline`. `idle_cap` bounds a stretch with no progress.
fn drive_handshake(
    conn: &mut rustls::ClientConnection,
    sock: &mut TcpStream,
    deadline: Instant,
    idle_cap: Duration,
) -> Result<(), HandshakeError> {
    let mut progress = Instant::now();
    while conn.is_handshaking() || conn.wants_write() {
        while conn.wants_write() {
            let time_left = remaining(deadline)?;
            set_deadline_timeout(sock, time_left.min(idle_cap))?;
            match conn.write_tls(sock) {
                Ok(0) => break,
                Ok(_) => progress = Instant::now(),
                Err(err) if is_socket_timeout(&err) => {
                    if progress.elapsed() >= idle_cap {
                        return Err(HandshakeError::Idle);
                    }
                    break;
                }
                Err(err) => return Err(HandshakeError::Peer(format!("tls handshake: {err}"))),
            }
        }
        if !conn.is_handshaking() {
            break;
        }
        let time_left = remaining(deadline)?;
        set_deadline_timeout(sock, time_left.min(idle_cap))?;
        match conn.read_tls(sock) {
            Ok(0) => return Err(HandshakeError::Peer("tls handshake: unexpected EOF".into())),
            Ok(_) => {
                progress = Instant::now();
                conn.process_new_packets()
                    .map_err(|err| HandshakeError::Peer(format!("tls handshake: {err}")))?;
            }
            Err(err) if is_socket_timeout(&err) => {
                if progress.elapsed() >= idle_cap {
                    return Err(HandshakeError::Idle);
                }
            }
            Err(err) => return Err(HandshakeError::Peer(format!("tls handshake: {err}"))),
        }
    }
    Ok(())
}

fn map_handshake_error(err: HandshakeError, log_url: &str, ip: IpAddr) -> SubscriptionError {
    match err {
        HandshakeError::Deadline => match fetch_time_left(log_url, Instant::now()) {
            Err(err) => err,
            Ok(_) => SubscriptionError::FetchFailed(format!("GET {log_url}: timed out")),
        },
        HandshakeError::Idle => handshake_timeout_error(log_url, ip),
        HandshakeError::Setup(message) | HandshakeError::Peer(message) => {
            SubscriptionError::FetchFailed(format!("GET {log_url} via {ip}: {message}"))
        }
    }
}

/// Why a deadline-bounded TLS dial failed.
#[derive(Debug)]
pub enum TlsDialError {
    /// The platform verifier or crypto provider could not start.
    Unavailable(String),
    /// The local arguments or socket setup failed.
    Local(String),
    /// The peer did not finish the exchange before the deadline.
    Remote(String),
}

impl std::fmt::Display for TlsDialError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(message) | Self::Local(message) | Self::Remote(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl std::error::Error for TlsDialError {}

fn dial_error(err: HandshakeError) -> TlsDialError {
    match err {
        HandshakeError::Setup(message) => TlsDialError::Local(message),
        HandshakeError::Deadline => TlsDialError::Remote("deadline exceeded".into()),
        HandshakeError::Idle => TlsDialError::Remote("handshake made no progress".into()),
        HandshakeError::Peer(message) => TlsDialError::Remote(message),
    }
}

/// A TLS session whose handshake and later reads re-check one deadline.
pub struct TlsSession {
    conn: rustls::ClientConnection,
    sock: TcpStream,
}

impl TlsSession {
    /// Fail when the process cannot build a platform-verified client.
    ///
    /// A successful config is cached. A failure is not, so a later call can
    /// try again.
    pub fn backend_ready() -> Result<(), TlsDialError> {
        tls_client_config()
            .map(|_| ())
            .map_err(|err| TlsDialError::Unavailable(err.to_string()))
    }

    pub fn connect(
        server_name: &str,
        address: IpAddr,
        port: u16,
        deadline: Instant,
    ) -> Result<Self, TlsDialError> {
        let config =
            tls_client_config().map_err(|err| TlsDialError::Unavailable(err.to_string()))?;
        let time_left = remaining(deadline).map_err(dial_error)?;
        let sock = TcpStream::connect_timeout(&SocketAddr::new(address, port), time_left)
            .map_err(|err| TlsDialError::Remote(format!("connect: {err}")))?;
        let name = ServerName::try_from(server_name.to_string())
            .map_err(|_| TlsDialError::Local("invalid server name".into()))?;
        let conn = rustls::ClientConnection::new(config, name)
            .map_err(|err| TlsDialError::Local(format!("tls: {err}")))?;
        let mut session = Self { conn, sock };
        drive_handshake(&mut session.conn, &mut session.sock, deadline, time_left)
            .map_err(dial_error)?;
        Ok(session)
    }

    pub fn write_all(&mut self, mut data: &[u8], deadline: Instant) -> Result<(), TlsDialError> {
        while !data.is_empty() {
            let wrote = self
                .conn
                .writer()
                .write(data)
                .map_err(|err| TlsDialError::Remote(format!("tls write: {err}")))?;
            if wrote == 0 {
                return Err(TlsDialError::Remote("tls write stalled".into()));
            }
            data = &data[wrote..];
            self.flush_writes(deadline)?;
        }
        self.flush_writes(deadline)
    }

    pub fn read_exact(&mut self, buf: &mut [u8], deadline: Instant) -> Result<(), TlsDialError> {
        let mut filled = 0;
        while filled < buf.len() {
            match self.conn.reader().read(&mut buf[filled..]) {
                Ok(0) => return Err(TlsDialError::Remote("tls read: unexpected EOF".into())),
                Ok(count) => filled += count,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    self.read_one_record(deadline)?;
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(err) => return Err(TlsDialError::Remote(format!("tls read: {err}"))),
            }
        }
        Ok(())
    }

    fn flush_writes(&mut self, deadline: Instant) -> Result<(), TlsDialError> {
        while self.conn.wants_write() {
            let time_left = remaining(deadline).map_err(dial_error)?;
            set_deadline_timeout(&self.sock, time_left).map_err(dial_error)?;
            match self.conn.write_tls(&mut self.sock) {
                Ok(0) => return Err(TlsDialError::Remote("tls write: unexpected EOF".into())),
                Ok(_) => {}
                Err(err) if is_socket_timeout(&err) => {
                    return Err(TlsDialError::Remote("tls write: deadline exceeded".into()));
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(err) => return Err(TlsDialError::Remote(format!("tls write: {err}"))),
            }
        }
        Ok(())
    }

    fn read_one_record(&mut self, deadline: Instant) -> Result<(), TlsDialError> {
        if self.conn.wants_write() {
            self.flush_writes(deadline)?;
        }
        let time_left = remaining(deadline).map_err(dial_error)?;
        set_deadline_timeout(&self.sock, time_left).map_err(dial_error)?;
        match self.conn.read_tls(&mut self.sock) {
            Ok(0) => Err(TlsDialError::Remote("tls read: unexpected EOF".into())),
            Ok(_) => self
                .conn
                .process_new_packets()
                .map(|_| ())
                .map_err(|err| TlsDialError::Remote(format!("tls read: {err}"))),
            Err(err) if is_socket_timeout(&err) => {
                Err(TlsDialError::Remote("tls read: deadline exceeded".into()))
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => Ok(()),
            Err(err) => Err(TlsDialError::Remote(format!("tls read: {err}"))),
        }
    }
}

#[derive(Debug)]
pub(crate) struct RawHttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl RawHttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub(crate) fn url_path_query(url: &str) -> Result<String, SubscriptionError> {
    let parsed = url::Url::parse(url)
        .map_err(|e| SubscriptionError::FetchFailed(format!("invalid subscription URL: {e}")))?;
    let mut path = parsed.path().to_string();
    if path.is_empty() {
        path = "/".to_string();
    }
    if let Some(q) = parsed.query() {
        path.push('?');
        path.push_str(q);
    }
    Ok(path)
}

fn ensure_crypto_provider() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Process-wide rustls client config using the OS trust store (SUB-3).
pub(crate) fn tls_client_config() -> Result<Arc<ClientConfig>, SubscriptionError> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    if let Some(config) = CONFIG.get() {
        return Ok(Arc::clone(config));
    }
    ensure_crypto_provider();
    let built = ClientConfig::with_platform_verifier()
        .map_err(|e| SubscriptionError::FetchFailed(format!("TLS platform verifier: {e}")))?;
    Ok(Arc::clone(CONFIG.get_or_init(|| Arc::new(built))))
}
/// One pinned TLS GET: connect to `ip`, present `host` as SNI, send
/// `path_query` with the given headers.
pub(crate) struct PinnedGet<'a> {
    pub host: &'a str,
    pub port: u16,
    pub ip: IpAddr,
    pub path_query: &'a str,
    pub user_agent: &'a str,
    pub conditional: &'a [(&'a str, &'a str)],
    pub log_url: &'a str,
    pub deadline: Instant,
}

pub(crate) fn tls_get_pinned(request: PinnedGet<'_>) -> Result<RawHttpResponse, SubscriptionError> {
    tls_get_pinned_with_config(request, tls_client_config()?)
}

fn tls_get_pinned_with_config(
    request: PinnedGet<'_>,
    config: Arc<ClientConfig>,
) -> Result<RawHttpResponse, SubscriptionError> {
    let PinnedGet {
        host,
        port,
        ip,
        path_query,
        user_agent,
        conditional,
        log_url,
        deadline,
    } = request;
    let time_left = fetch_time_left(log_url, deadline)?;
    let addr = SocketAddr::new(ip, port);
    let stream = TcpStream::connect_timeout(&addr, time_left.min(FETCH_TIMEOUT)).map_err(|e| {
        SubscriptionError::FetchFailed(format!("GET {log_url} via {ip}: connect: {e}"))
    })?;

    let server_name = ServerName::try_from(host.to_string()).map_err(|_| {
        SubscriptionError::FetchFailed(format!("GET {log_url}: invalid TLS server name"))
    })?;
    let conn = rustls::ClientConnection::new(config, server_name)
        .map_err(|e| SubscriptionError::FetchFailed(format!("GET {log_url} via {ip}: tls: {e}")))?;
    let mut tls = rustls::StreamOwned::new(conn, stream);
    drive_handshake(&mut tls.conn, &mut tls.sock, deadline, FETCH_TIMEOUT)
        .map_err(|err| map_handshake_error(err, log_url, ip))?;

    // `Accept` must be present: some subscription frontends WAF-reject requests
    // without it (HTTP 403) regardless of TLS/HTTP version.
    // `Accept-Encoding: gzip, identity` plus gzip decode (below) covers
    // servers that ignore identity-only requests.
    let user_agent = sanitize_http_header_value(user_agent)?;
    let mut req = format!(
        "GET {path_query} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nUser-Agent: {user_agent}\r\nAccept: */*\r\nAccept-Encoding: gzip, identity\r\n"
    );
    for (k, v) in conditional {
        let safe = sanitize_http_header_value(v)?;
        req.push_str(&format!("{k}: {safe}\r\n"));
    }
    req.push_str("\r\n");

    // Re-check the deadline before sending the request: the handshake may have
    // consumed the remaining budget.
    let time_left = fetch_time_left(log_url, deadline)?;
    set_io_timeout(&tls.sock, time_left.min(FETCH_TIMEOUT), log_url, ip)?;
    tls.write_all(req.as_bytes()).map_err(|e| {
        SubscriptionError::FetchFailed(format!("GET {log_url} via {ip}: write: {e}"))
    })?;

    // Read the response with a per-read timeout plus a hard overall deadline:
    // a server that drips one byte at a time can otherwise reset the read
    // timeout forever. `StreamOwned` exposes the socket so the timeout can be
    // lowered as the budget shrinks.
    let mut raw = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let time_left = fetch_time_left(log_url, deadline)?;
        set_io_timeout(&tls.sock, time_left.min(FETCH_TIMEOUT), log_url, ip)?;
        match tls.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > MAX_RAW_RESPONSE_BYTES {
                    return Err(SubscriptionError::BodyRejected(body_too_large()));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if is_socket_timeout(&err) => {
                // The read timeout is clamped to the overall deadline, so a
                // socket timeout is a fetch timeout. Report the deadline cause
                // when it is already past, otherwise the per-read cause.
                return Err(fetch_time_left(log_url, deadline).err().unwrap_or_else(|| {
                    SubscriptionError::FetchFailed(format!(
                        "GET {log_url} via {ip}: read timed out"
                    ))
                }));
            }
            Err(e) => {
                return Err(SubscriptionError::FetchFailed(format!(
                    "GET {log_url} via {ip}: read: {e}"
                )))
            }
        }
    }
    parse_http_response(&raw).map_err(|e| match e {
        ResponseError::TooLarge => SubscriptionError::BodyRejected(e.to_string()),
        ResponseError::Malformed(message) => {
            SubscriptionError::FetchFailed(format!("GET {log_url} via {ip}: parse: {message}"))
        }
    })
}

pub(crate) enum DownloadHop {
    Redirect(String),
    Saved,
}

pub(crate) struct DownloadTarget<'a> {
    pub host: &'a str,
    pub port: u16,
    pub ip: IpAddr,
    pub path_query: &'a str,
    pub log_url: &'a str,
}

/// HTTPS GET that writes a successful body to `dest`. Redirects return the
/// Location and do not create the file. The body cap is the caller's, so a
/// release APK can exceed the subscription fetch limit without raising it.
pub(crate) fn tls_download_pinned(
    target: DownloadTarget<'_>,
    max_bytes: u64,
    dest: &std::path::Path,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<DownloadHop, SubscriptionError> {
    let DownloadTarget {
        host,
        port,
        ip,
        path_query,
        log_url,
    } = target;
    let fail = |detail: String| {
        SubscriptionError::FetchFailed(format!("GET {log_url} via {ip}: {detail}"))
    };
    let addr = SocketAddr::new(ip, port);
    let mut stream = TcpStream::connect_timeout(&addr, FETCH_TIMEOUT)
        .map_err(|e| fail(format!("connect: {e}")))?;
    let _ = stream.set_read_timeout(Some(FETCH_TIMEOUT));
    let _ = stream.set_write_timeout(Some(FETCH_TIMEOUT));

    let server_name = ServerName::try_from(host.to_string())
        .map_err(|_| fail("invalid TLS server name".into()))?;
    let config = tls_client_config()?;
    let mut conn = rustls::ClientConnection::new(config, server_name)
        .map_err(|e| fail(format!("tls: {e}")))?;
    let mut tls = rustls::Stream::new(&mut conn, &mut stream);

    let req = format!(
        "GET {path_query} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nUser-Agent: ice-box/0.1\r\nAccept: */*\r\nAccept-Encoding: identity\r\n\r\n"
    );
    tls.write_all(req.as_bytes())
        .map_err(|e| fail(format!("write: {e}")))?;

    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let header_end = loop {
        if buf.len() > MAX_HTTP_HEADER_BYTES {
            return Err(fail("HTTP headers are too large".into()));
        }
        let n = tls.read(&mut tmp).map_err(|e| fail(format!("read: {e}")))?;
        if n == 0 {
            return Err(fail("response ended before HTTP headers".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let prefetched = buf.split_off(header_end + 4);
    let header_text =
        std::str::from_utf8(&buf).map_err(|e| fail(format!("header not utf-8: {e}")))?;
    let mut lines = header_text.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|part| part.parse().ok())
        .ok_or_else(|| fail(format!("bad status line: {status_line}")))?;
    let mut headers = Vec::new();
    for line in lines {
        if let Some((key, value)) = line.split_once(':') {
            headers.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    let header = |name: &str| -> Option<&str> {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };

    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        let location = header("location")
            .ok_or_else(|| fail(format!("redirect HTTP {status} without Location")))?;
        return Ok(DownloadHop::Redirect(location.to_string()));
    }
    if !(200..300).contains(&status) {
        return Err(fail(format!("HTTP {status}")));
    }
    if header("Transfer-Encoding").is_some_and(|value| value.eq_ignore_ascii_case("chunked")) {
        return Err(fail("chunked update downloads are not supported".into()));
    }
    let content_length = match header("Content-Length") {
        Some(raw) => {
            let len: u64 = raw
                .parse()
                .map_err(|_| fail(format!("invalid Content-Length: {raw}")))?;
            if len == 0 || len > max_bytes {
                return Err(fail(format!("body exceeds {max_bytes} bytes")));
            }
            Some(len)
        }
        None => None,
    };

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| fail(format!("create download dir: {e}")))?;
    }
    let mut file =
        std::fs::File::create(dest).map_err(|e| fail(format!("create download: {e}")))?;
    let mut written: u64 = 0;
    let take = match content_length {
        Some(len) => prefetched.len().min(len as usize),
        None => prefetched.len(),
    };
    if let Err(detail) = append_download_chunk(
        &mut file,
        &mut written,
        &prefetched[..take],
        max_bytes,
        content_length,
        progress,
    ) {
        let _ = std::fs::remove_file(dest);
        return Err(fail(detail));
    }
    loop {
        if content_length.is_some_and(|len| written >= len) {
            break;
        }
        let n = match tls.read(&mut tmp) {
            Ok(n) => n,
            Err(err) => {
                let _ = std::fs::remove_file(dest);
                return Err(fail(format!("read: {err}")));
            }
        };
        if n == 0 {
            break;
        }
        let take = match content_length {
            Some(len) => n.min((len - written) as usize),
            None => n,
        };
        if let Err(detail) = append_download_chunk(
            &mut file,
            &mut written,
            &tmp[..take],
            max_bytes,
            content_length,
            progress,
        ) {
            let _ = std::fs::remove_file(dest);
            return Err(fail(detail));
        }
    }
    if content_length.is_some_and(|len| written != len) || written == 0 {
        let _ = std::fs::remove_file(dest);
        return Err(fail("response truncated".into()));
    }
    if let Err(err) = file.sync_all() {
        let _ = std::fs::remove_file(dest);
        return Err(fail(format!("sync download: {err}")));
    }
    Ok(DownloadHop::Saved)
}

fn append_download_chunk(
    file: &mut std::fs::File,
    written: &mut u64,
    chunk: &[u8],
    max_bytes: u64,
    content_length: Option<u64>,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(), String> {
    if chunk.is_empty() {
        return Ok(());
    }
    let next = written.saturating_add(chunk.len() as u64);
    if next > max_bytes || content_length.is_some_and(|len| next > len) {
        return Err(format!("body exceeds {max_bytes} bytes"));
    }
    file.write_all(chunk)
        .map_err(|e| format!("write download: {e}"))?;
    *written = next;
    progress(*written, content_length);
    Ok(())
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn body_too_large() -> String {
    format!("body exceeds {MAX_BODY_BYTES} bytes")
}

/// Why a raw HTTP response could not be turned into a body. Over-limit bodies
/// are a kind of their own so callers can report them as
/// [`SubscriptionError::BodyRejected`] without matching on message text.
#[derive(Debug, PartialEq, Eq)]
enum ResponseError {
    TooLarge,
    Malformed(String),
}

impl From<String> for ResponseError {
    fn from(message: String) -> Self {
        Self::Malformed(message)
    }
}

impl From<&str> for ResponseError {
    fn from(message: &str) -> Self {
        Self::Malformed(message.to_string())
    }
}

impl std::fmt::Display for ResponseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => f.write_str(&body_too_large()),
            Self::Malformed(message) => f.write_str(message),
        }
    }
}

fn decode_chunked_body(raw_body: &[u8]) -> Result<Vec<u8>, ResponseError> {
    let mut out = Vec::new();
    let mut rest = raw_body;
    loop {
        let line_end = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "chunked body: missing chunk size line".to_string())?;
        let size_line = std::str::from_utf8(&rest[..line_end])
            .map_err(|e| format!("chunked body: size line not utf-8: {e}"))?;
        let size = usize::from_str_radix(size_line.trim(), 16)
            .map_err(|_| format!("chunked body: invalid chunk size: {size_line}"))?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            break;
        }
        if out.len().saturating_add(size) > MAX_BODY_BYTES {
            return Err(ResponseError::TooLarge);
        }
        if rest.len() < size + 2 {
            return Err("chunked body: truncated chunk data".into());
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
    Ok(out)
}

fn extract_body(raw_body: &[u8], headers: &[(String, String)]) -> Result<Vec<u8>, ResponseError> {
    if header_value(headers, "Transfer-Encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
    {
        return decode_chunked_body(raw_body);
    }

    if let Some(cl) = header_value(headers, "Content-Length") {
        let len: usize = cl
            .parse()
            .map_err(|_| format!("invalid Content-Length: {cl}"))?;
        if len > MAX_BODY_BYTES {
            return Err(ResponseError::TooLarge);
        }
        if raw_body.len() < len {
            return Err(format!(
                "response truncated: expected {len} bytes, got {}",
                raw_body.len()
            )
            .into());
        }
        return Ok(raw_body[..len].to_vec());
    }

    if raw_body.len() > MAX_BODY_BYTES {
        return Err(ResponseError::TooLarge);
    }
    Ok(raw_body.to_vec())
}

fn decode_content_encoding(
    body: Vec<u8>,
    headers: &[(String, String)],
) -> Result<Vec<u8>, ResponseError> {
    let Some(raw) = header_value(headers, "Content-Encoding") else {
        return Ok(body);
    };
    let encoding = raw.split(',').next().unwrap_or(raw).trim();
    if encoding.is_empty() || encoding.eq_ignore_ascii_case("identity") {
        return Ok(body);
    }
    if encoding.eq_ignore_ascii_case("gzip") || encoding.eq_ignore_ascii_case("x-gzip") {
        let mut decoder = GzDecoder::new(body.as_slice()).take(MAX_BODY_BYTES as u64 + 1);
        let mut out = Vec::new();
        decoder
            .read_to_end(&mut out)
            .map_err(|e| format!("gzip decode: {e}"))?;
        if out.len() > MAX_BODY_BYTES {
            return Err(ResponseError::TooLarge);
        }
        return Ok(out);
    }
    Err(format!("unsupported Content-Encoding: {encoding}").into())
}

fn parse_http_response(raw: &[u8]) -> Result<RawHttpResponse, ResponseError> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "missing HTTP header terminator".to_string())?;
    let header_text =
        std::str::from_utf8(&raw[..header_end]).map_err(|e| format!("header not utf-8: {e}"))?;
    let mut lines = header_text.split("\r\n");
    let status_line = lines.next().ok_or("empty response")?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("bad status line: {status_line}"))?;
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let raw_body = &raw[(header_end + 4)..];
    let body = extract_body(raw_body, &headers)?;
    let body = if body.is_empty() || matches!(status, 100..=199 | 204 | 304) {
        body
    } else {
        decode_content_encoding(body, &headers)?
    };
    Ok(RawHttpResponse {
        status,
        headers,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::FETCH_TOTAL_TIMEOUT;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn parse_simple_http_response() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
        let resp = parse_http_response(raw).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"hello");
        assert_eq!(resp.header("Content-Length"), Some("5"));
    }

    #[test]
    fn parse_chunked_http_response() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        let resp = parse_http_response(raw).unwrap();
        assert_eq!(resp.body, b"hello");
    }

    #[test]
    fn parse_gzip_http_response() {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(br#"{"ok":true}"#).unwrap();
        let gz = encoder.finish().unwrap();
        let mut raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
            gz.len()
        )
        .into_bytes();
        raw.extend_from_slice(&gz);
        let resp = parse_http_response(&raw).unwrap();
        assert_eq!(resp.body, br#"{"ok":true}"#);
    }

    #[test]
    fn parse_rejects_oversized_content_length() {
        let cl = (MAX_BODY_BYTES + 1).to_string();
        let raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {cl}\r\n\r\n{}",
            "x".repeat(MAX_BODY_BYTES + 1)
        );
        let err = parse_http_response(raw.as_bytes()).unwrap_err();
        assert_eq!(err, ResponseError::TooLarge);
    }

    #[test]
    fn parse_rejects_oversized_connection_close_body() {
        let body = "x".repeat(MAX_BODY_BYTES + 1);
        let raw = format!("HTTP/1.1 200 OK\r\n\r\n{body}");
        let err = parse_http_response(raw.as_bytes()).unwrap_err();
        assert_eq!(err, ResponseError::TooLarge);
    }

    #[test]
    fn sanitize_rejects_crlf_in_header_values() {
        let err = sanitize_http_header_value("etag\r\nInjected: yes").unwrap_err();
        assert!(err.to_string().contains("invalid characters"));
    }

    #[test]
    fn url_path_query_includes_query() {
        assert_eq!(
            url_path_query("https://example.com/a/b?x=1").unwrap(),
            "/a/b?x=1"
        );
    }

    #[test]
    fn a_stalled_handshake_stops_at_the_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let Ok((sock, _)) = listener.accept() else {
                return;
            };
            std::thread::sleep(Duration::from_millis(800));
            drop(sock);
        });
        let started = Instant::now();
        let err = TlsSession::connect(
            "localhost",
            addr.ip(),
            addr.port(),
            Instant::now() + Duration::from_millis(200),
        );
        assert!(err.is_err(), "a peer that sends nothing is not a resolver");
        assert!(
            started.elapsed() < Duration::from_millis(700),
            "the deadline must bound the handshake, elapsed {:?}",
            started.elapsed()
        );
        server.join().expect("server");
    }

    #[test]
    fn tls_client_config_is_cached() {
        let a = tls_client_config().expect("platform verifier");
        let b = tls_client_config().expect("platform verifier");
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn fetch_gzip_body_from_private_ca_tls_server() {
        ensure_crypto_provider();
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert_der = rustls::pki_types::CertificateDer::from(certified.cert.der().to_vec());
        let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()),
        );
        let server_config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)
            .expect("server cert");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(false).unwrap();
        let addr = listener.local_addr().unwrap();

        let mut body = Vec::new();
        {
            let mut encoder = GzEncoder::new(&mut body, Compression::default());
            encoder.write_all(br#"{"outbounds":[]}"#).unwrap();
            encoder.finish().unwrap();
        }
        let response = {
            let mut raw = format!(
                "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            raw.extend_from_slice(&body);
            raw
        };

        let server = std::thread::spawn(move || {
            let (mut tcp, _) = listener.accept().expect("accept");
            let mut conn =
                rustls::ServerConnection::new(Arc::new(server_config)).expect("server conn");
            let request = {
                let mut tls = rustls::Stream::new(&mut conn, &mut tcp);
                let mut req = [0u8; 1024];
                let n = tls.read(&mut req).unwrap_or(0);
                tls.write_all(&response).expect("write");
                tls.flush().expect("flush");
                String::from_utf8_lossy(&req[..n]).into_owned()
            };
            // rustls clients treat TCP EOF without close_notify as an error.
            conn.send_close_notify();
            while conn.wants_write() {
                conn.write_tls(&mut tcp).expect("close_notify");
            }
            request
        });

        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).expect("trust test CA");
        let client = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let resp = tls_get_pinned_with_config(
            PinnedGet {
                host: "localhost",
                port: addr.port(),
                ip: addr.ip(),
                path_query: "/",
                user_agent: "sing-box/1.14.4",
                conditional: &[],
                log_url: "https://localhost/",
                deadline: Instant::now() + FETCH_TOTAL_TIMEOUT,
            },
            Arc::new(client),
        )
        .expect("pinned GET");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, br#"{"outbounds":[]}"#);
        let request = server.join().expect("server");
        assert!(
            request.contains("\r\nUser-Agent: sing-box/1.14.4\r\n"),
            "{request}"
        );
    }

    #[test]
    fn fetch_deadline_cuts_off_a_slow_tls_body() {
        ensure_crypto_provider();
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert_der = rustls::pki_types::CertificateDer::from(certified.cert.der().to_vec());
        let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()),
        );
        let server_config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)
            .expect("server cert");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server_stop = Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            let Ok((mut tcp, _)) = listener.accept() else {
                return;
            };
            let mut conn =
                rustls::ServerConnection::new(Arc::new(server_config)).expect("server conn");
            {
                let mut tls = rustls::Stream::new(&mut conn, &mut tcp);
                let mut req = [0u8; 1024];
                let _ = tls.read(&mut req);
                // The client may already have hit its deadline under load.
                if tls
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n",
                    )
                    .is_err()
                {
                    return;
                }
                // Drip one byte at a time: every read succeeds inside the
                // per-read timeout, so only the overall deadline can stop it.
                while !server_stop.load(std::sync::atomic::Ordering::SeqCst) {
                    if tls.write_all(b"x").is_err() {
                        break;
                    }
                    let _ = tls.flush();
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            conn.send_close_notify();
            while conn.wants_write() {
                // The client may have dropped the socket after hitting its
                // deadline, so a failed close_notify is expected: stop instead
                // of retrying forever and hanging join().
                if conn.write_tls(&mut tcp).is_err() {
                    break;
                }
            }
        });

        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).expect("trust test CA");
        let client = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let started = Instant::now();
        let err = tls_get_pinned_with_config(
            PinnedGet {
                host: "localhost",
                port: addr.port(),
                ip: addr.ip(),
                path_query: "/",
                user_agent: "ice-box/0.1",
                conditional: &[],
                log_url: "https://localhost/",
                deadline: Instant::now() + std::time::Duration::from_millis(500),
            },
            Arc::new(client),
        )
        .expect_err("a dripping TLS body must not outlive the overall fetch deadline");
        let elapsed = started.elapsed();
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        server.join().expect("server");

        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "took {elapsed:?}"
        );
        assert!(err.to_string().contains("timed out"), "{err}");
    }

    #[test]
    fn fetch_deadline_cuts_off_a_slow_tls_handshake() {
        ensure_crypto_provider();
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert_der = rustls::pki_types::CertificateDer::from(certified.cert.der().to_vec());
        let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()),
        );
        let server_config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)
            .expect("server cert");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server_stop = Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            let Ok((mut tcp, _)) = listener.accept() else {
                return;
            };
            let mut conn =
                rustls::ServerConnection::new(Arc::new(server_config)).expect("server conn");
            // Read the ClientHello, then stage the server flight. The client
            // may already have hit its deadline under load.
            let mut buf = [0u8; 4096];
            while !conn.wants_write() {
                let Ok(n) = tcp.read(&mut buf) else {
                    return;
                };
                if n == 0 {
                    return;
                }
                if conn.read_tls(&mut &buf[..n]).is_err() || conn.process_new_packets().is_err() {
                    return;
                }
            }
            let mut flight = Vec::new();
            while conn.wants_write() {
                if conn.write_tls(&mut flight).is_err() {
                    return;
                }
            }
            // Drip the handshake one byte at a time: every read succeeds inside
            // the per-read timeout, so only the overall deadline can stop it.
            for byte in flight {
                if server_stop.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                if tcp.write_all(&[byte]).is_err() {
                    return;
                }
                let _ = tcp.flush();
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });

        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).expect("trust test CA");
        let client = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let started = Instant::now();
        let err = tls_get_pinned_with_config(
            PinnedGet {
                host: "localhost",
                port: addr.port(),
                ip: addr.ip(),
                path_query: "/",
                user_agent: "ice-box/0.1",
                conditional: &[],
                log_url: "https://localhost/",
                deadline: Instant::now() + std::time::Duration::from_millis(500),
            },
            Arc::new(client),
        )
        .expect_err("a dripping TLS handshake must not outlive the overall fetch deadline");
        let elapsed = started.elapsed();
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        server.join().expect("server");

        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "took {elapsed:?}"
        );
        assert!(err.to_string().contains("timed out"), "{err}");
    }

    #[test]
    fn parse_skips_gzip_on_empty_not_modified() {
        let raw = b"HTTP/1.1 304 Not Modified\r\nContent-Encoding: gzip\r\n\r\n";
        let resp = parse_http_response(raw).unwrap();
        assert_eq!(resp.status, 304);
        assert!(resp.body.is_empty());
    }
}
