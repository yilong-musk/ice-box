// SPDX-License-Identifier: GPL-3.0-or-later

//! App-side client for the privileged helper daemon (`docs/tun.md`).
//!
//! [`HelperCoreCoordinator`] speaks the wire protocol
//! ([`crate::helper_protocol`]): connect, send one frame, read one frame, map
//! the result. All policy lives in the daemon. An unreachable or unauthorized
//! helper fails closed with `tun.permission_required` before any OS mutation.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::coordinator::CoreCoordinator;
use crate::error::{ErrorCode, TunError};
use crate::helper_protocol::{
    decode_response, encode_request, is_core_session, validate_config_path, HelperCommand,
    HelperRequest, HelperResponse, CORE_SESSION_FILE, DEFAULT_SOCKET_PATH, MAX_FRAME_BYTES,
};

/// Env override for the helper socket path (dev runners, tests, and the
/// live acceptance script point at a non-default location).
pub const ENV_HELPER_SOCKET: &str = "ICE_BOX_TUN_HELPER_SOCKET";
/// Env override for the per-installation token (dev / acceptance). The
/// production client reads the token file the installer wrote into the app
/// data dir (`helper-token`, mode 0600, owned by the installing uid).
pub const ENV_HELPER_TOKEN: &str = "ICE_BOX_TUN_HELPER_TOKEN";
/// Token file name inside the app data dir, written by the installer.
pub const HELPER_TOKEN_FILE: &str = "helper-token";
/// Bounded connect / read / write timeouts so a dead helper fails fast
/// instead of hanging a capture transition.
const IPC_TIMEOUT: Duration = Duration::from_secs(3);
/// Read bound for `Stop` roundtrips only. The daemon replies to a Stop only
/// after its own TERM→KILL grace has finished (5 s TERM + 2 s KILL in
/// `ice-helper`), so the generic 3 s IPC timeout would abort the roundtrip
/// while the daemon is still killing the core — falsely failing a TUN
/// disable / reclaim and forcing a fail-closed RecoveryRequired on a stop
/// that actually succeeds moments later. The whole disable / recovery path is
/// serialized under the orchestration lock, so waiting for the daemon's full
/// grace is safe and bounded.
const STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// `Start` (and `SetDns`) must cover the same runner-mutex wait as `Stop`.
/// The helper authenticates, then blocks on the mutex; a just-killed app's
/// Stop can still be inside TERM→KILL while this process's first Start is
/// already waiting. macOS surfaces `SO_RCVTIMEO` as `EAGAIN` (os error 35).
const START_TIMEOUT: Duration = STOP_TIMEOUT;
/// Short read bound for UI status probes: a dead-but-present daemon must
/// never stall a 2 s status poll.
const STATUS_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// Resolve the helper socket path: `ICE_BOX_TUN_HELPER_SOCKET` when set,
/// otherwise the well-known path the daemon binds.
pub fn helper_socket_path() -> PathBuf {
    std::env::var(ENV_HELPER_SOCKET)
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(DEFAULT_SOCKET_PATH))
}

/// Resolve the per-installation token: `ICE_BOX_TUN_HELPER_TOKEN` when set,
/// otherwise `<data_dir>/helper-token` (written by the installer). A missing
/// token is a `permission_required` outcome — the helper was never installed
/// or authorized.
pub fn helper_token(data_dir: &Path) -> Result<String, TunError> {
    if let Ok(token) = std::env::var(ENV_HELPER_TOKEN) {
        if !token.is_empty() {
            return Ok(token);
        }
    }
    let token_file = data_dir.join(HELPER_TOKEN_FILE);
    let raw = std::fs::read_to_string(&token_file).map_err(|e| {
        TunError::new(
            ErrorCode::TunPermissionRequired,
            format!(
                "privileged helper not installed or not authorized (no {}): {e}",
                token_file.display()
            ),
        )
    })?;
    let token = raw.trim();
    if token.is_empty() {
        return Err(TunError::new(
            ErrorCode::TunPermissionRequired,
            format!("helper token file is empty: {}", token_file.display()),
        ));
    }
    Ok(token.to_string())
}

/// One request/response roundtrip over a fresh connection. The daemon
/// handles one frame per connection, so the client reconnects per command.
pub fn roundtrip(socket: &Path, request: &HelperRequest) -> Result<HelperResponse, TunError> {
    roundtrip_with_timeout(socket, request, IPC_TIMEOUT)
}

/// [`roundtrip`] with an explicit I/O bound. The short-bound variant is for
/// read-only UI status probes.
pub fn roundtrip_with_timeout(
    socket: &Path,
    request: &HelperRequest,
    timeout: Duration,
) -> Result<HelperResponse, TunError> {
    let mut stream = UnixStream::connect(socket).map_err(|e| {
        TunError::new(
            ErrorCode::TunPermissionRequired,
            format!(
                "privileged helper unreachable at {}: {e} (install and authorize the helper, or use the dev sudo path)",
                socket.display()
            )
        )
    })?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();

    let mut line = encode_request(request)?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .map_err(|e| map_helper_io("write helper request", e))?;
    stream.flush().ok();

    let mut reader = BufReader::new(stream).take((MAX_FRAME_BYTES + 3) as u64);
    let mut response = Vec::new();
    let bytes_read = reader
        .read_until(b'\n', &mut response)
        .map_err(|e| map_helper_io("read helper response", e))?;
    if bytes_read == 0 {
        return Err(TunError::new(
            ErrorCode::TunApplyFailed,
            "privileged helper closed the connection before sending a response",
        ));
    }
    if bytes_read > MAX_FRAME_BYTES + 2 && !response.ends_with(b"\n") {
        return Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("helper response exceeded {MAX_FRAME_BYTES}-byte frame limit"),
        ));
    }
    decode_response(&response)
}

fn helper_io_timed_out(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ) || matches!(
        err.raw_os_error(),
        Some(libc::EAGAIN) | Some(libc::ETIMEDOUT)
    )
}

fn read_core_session(data_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(data_dir.join(CORE_SESSION_FILE)).ok()?;
    let session = raw.trim();
    is_core_session(session).then(|| session.to_string())
}

fn map_helper_io(what: &str, err: std::io::Error) -> TunError {
    if helper_io_timed_out(&err) {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!(
                "{what} timed out waiting for the helper (it may still be stopping the previous core)"
            ),
        )
    } else {
        TunError::new(ErrorCode::TunApplyFailed, format!("{what}: {err}"))
    }
}

/// [`CoreCoordinator`] backed by the privileged helper daemon.
pub struct HelperCoreCoordinator {
    socket: PathBuf,
    token: String,
    data_dir: PathBuf,
    /// Session returned by the `Start` this process issued. A coordinator
    /// created later reads [`CORE_SESSION_FILE`] instead. The client never
    /// writes that file.
    session: Option<String>,
}

impl HelperCoreCoordinator {
    /// `data_dir` is the app data root; the daemon must have been installed
    /// with that same directory so its path allowlist matches.
    pub fn new(socket: PathBuf, token: String, data_dir: PathBuf) -> Self {
        Self {
            socket,
            token,
            data_dir,
            session: None,
        }
    }

    /// Create the coordinator from the environment (dev/acceptance) or the
    /// installed token file; fails with `permission_required` when the
    /// helper is absent.
    pub fn from_data_dir(data_dir: &Path) -> Result<Self, TunError> {
        Ok(Self {
            socket: helper_socket_path(),
            token: helper_token(data_dir)?,
            data_dir: data_dir.to_path_buf(),
            session: None,
        })
    }

    fn request_with_timeout(
        &self,
        command: HelperCommand,
        timeout: Duration,
    ) -> Result<HelperResponse, TunError> {
        roundtrip_with_timeout(
            &self.socket,
            &HelperRequest {
                v: crate::helper_protocol::PROTOCOL_VERSION,
                token: self.token.clone(),
                command,
            },
            timeout,
        )
    }

    /// Truncate the helper's fixed core log in place. The daemon uses its
    /// installed path; the client never supplies one.
    pub fn truncate_core_log(&self) -> Result<(), TunError> {
        let response = self.request_with_timeout(HelperCommand::TruncateCoreLog, START_TIMEOUT)?;
        match response.into_error() {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

impl CoreCoordinator for HelperCoreCoordinator {
    fn start_with_config(&mut self, config_path: &Path) -> Result<u32, TunError> {
        // Local allowlist preflight (the daemon re-validates; this fails fast
        // with a clearer error before any IPC).
        let _canonical = validate_config_path(&self.data_dir, &config_path.to_string_lossy())?;
        let response = self.request_with_timeout(
            HelperCommand::Start {
                config: config_path.to_string_lossy().into_owned(),
            },
            START_TIMEOUT,
        )?;
        match &response {
            HelperResponse {
                ok: true,
                pid: Some(pid),
                ..
            } => {
                let Some(stored) = response
                    .session
                    .clone()
                    .filter(|value| is_core_session(value))
                else {
                    return Err(TunError::new(
                        ErrorCode::TunApplyFailed,
                        "helper started the core but returned no session",
                    ));
                };
                self.session = Some(stored);
                Ok(*pid)
            }
            HelperResponse {
                ok: true,
                pid: None,
                ..
            } => Err(TunError::new(
                ErrorCode::TunApplyFailed,
                "helper started the core but returned no pid",
            )),
            HelperResponse { ok: false, .. } => Err(response.into_error().unwrap_or_else(|| {
                TunError::new(ErrorCode::TunApplyFailed, "helper rejected the start")
            })),
        }
    }

    fn stop(&mut self) -> Result<(), TunError> {
        let session = self
            .session
            .clone()
            .or_else(|| read_core_session(&self.data_dir));
        let response = self.request_with_timeout(HelperCommand::Stop { session }, STOP_TIMEOUT)?;
        match response.into_error() {
            Some(err) => Err(err),
            None => {
                self.session = None;
                Ok(())
            }
        }
    }

    fn set_dns(&mut self, service: &str, servers: &[String]) -> Result<(), TunError> {
        crate::helper_protocol::validate_set_dns(service, servers)?;
        let response = self.request_with_timeout(
            HelperCommand::SetDns {
                service: service.to_string(),
                servers: servers.to_vec(),
            },
            START_TIMEOUT,
        )?;
        match response.into_error() {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

/// Probe whether an authorized helper is reachable right now. Read-only:
/// connects and sends a `Status` frame; never mutates the OS. Used by
/// `create_backend` to pick the helper coordinator over the fail-closed
/// deferred one.
pub fn helper_reachable(socket: &Path, token: &str) -> bool {
    let request = HelperRequest {
        v: crate::helper_protocol::PROTOCOL_VERSION,
        token: token.to_string(),
        command: HelperCommand::Status,
    };
    match roundtrip(socket, &request) {
        Ok(response) => response.ok,
        Err(_) => false,
    }
}

/// Classification of a bounded `Status` probe against the privileged helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HelperProbeOutcome {
    /// Connected and authenticated (`ok: true`).
    Authorized,
    /// Socket connected, but `Status` timed out (daemon is transiently busy);
    /// callers should keep `HelperCoreCoordinator` so Stop/Start can wait out
    /// the longer IPC bound instead of downgrading to `DeferredCoreCoordinator`.
    BusyTimeout,
    /// Socket unreachable, rejected, or unauthorized.
    Unavailable,
}

pub(crate) fn probe_helper_bounded(socket: &Path, token: &str) -> HelperProbeOutcome {
    let mut stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(_) => return HelperProbeOutcome::Unavailable,
    };
    stream.set_read_timeout(Some(STATUS_PROBE_TIMEOUT)).ok();
    stream.set_write_timeout(Some(STATUS_PROBE_TIMEOUT)).ok();

    let request = HelperRequest {
        v: crate::helper_protocol::PROTOCOL_VERSION,
        token: token.to_string(),
        command: HelperCommand::Status,
    };
    let Ok(mut line) = encode_request(&request) else {
        return HelperProbeOutcome::Unavailable;
    };
    line.push(b'\n');
    if let Err(err) = stream.write_all(&line) {
        return if helper_io_timed_out(&err) {
            HelperProbeOutcome::BusyTimeout
        } else {
            HelperProbeOutcome::Unavailable
        };
    }
    stream.flush().ok();

    let mut reader = BufReader::new(stream).take((MAX_FRAME_BYTES + 3) as u64);
    let mut response = Vec::new();
    match reader.read_until(b'\n', &mut response) {
        Ok(0) => HelperProbeOutcome::Unavailable,
        Ok(_) => match decode_response(&response) {
            Ok(resp) if resp.ok => HelperProbeOutcome::Authorized,
            _ => HelperProbeOutcome::Unavailable,
        },
        Err(err) if helper_io_timed_out(&err) => HelperProbeOutcome::BusyTimeout,
        Err(_) => HelperProbeOutcome::Unavailable,
    }
}

/// UI-status probe: the same read-only `Status` roundtrip with a short
/// timeout so a dead-but-present daemon fails fast (status is polled every
/// ~2 s). Returns false when the helper is absent, unauthorized, or stuck.
pub fn helper_reachable_bounded(socket: &Path, token: &str) -> bool {
    probe_helper_bounded(socket, token) == HelperProbeOutcome::Authorized
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::helper_protocol::PROTOCOL_VERSION;

    /// Tests that read/modify process env must run serialized.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn token_from_env_overrides_file() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::set_var(ENV_HELPER_TOKEN, "env-token");
        let dir = std::env::temp_dir();
        assert_eq!(helper_token(&dir).unwrap(), "env-token");
        std::env::remove_var(ENV_HELPER_TOKEN);
    }

    #[test]
    fn token_from_file_is_trimmed() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::remove_var(ENV_HELPER_TOKEN);
        let dir = std::env::temp_dir().join(format!(
            "ice-helper-token-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(HELPER_TOKEN_FILE), "  file-token\n").unwrap();
        assert_eq!(helper_token(&dir).unwrap(), "file-token");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_token_is_permission_required() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::remove_var(ENV_HELPER_TOKEN);
        let dir = std::env::temp_dir().join(format!(
            "ice-helper-notoken-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let err = helper_token(&dir).unwrap_err();
        assert_eq!(err.code, ErrorCode::TunPermissionRequired);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unreachable_socket_reports_permission_required() {
        let request = HelperRequest {
            v: PROTOCOL_VERSION,
            token: "t".into(),
            command: HelperCommand::Status,
        };
        let err = roundtrip(Path::new("/nonexistent/ice-box-helper.sock"), &request).unwrap_err();
        assert_eq!(err.code, ErrorCode::TunPermissionRequired);
        assert!(!helper_reachable(
            Path::new("/nonexistent/ice-box-helper.sock"),
            "t"
        ));
    }

    #[test]
    fn start_timeout_covers_a_queued_stop() {
        assert_eq!(START_TIMEOUT, STOP_TIMEOUT);
        assert!(START_TIMEOUT > IPC_TIMEOUT);
    }

    #[test]
    fn helper_io_maps_would_block_as_timeout() {
        let err = std::io::Error::from_raw_os_error(libc::EAGAIN);
        assert!(helper_io_timed_out(&err));
        let mapped = map_helper_io("read helper response", err);
        assert_eq!(mapped.code, ErrorCode::TunApplyFailed);
        assert!(
            mapped.message.contains("timed out waiting for the helper"),
            "{}",
            mapped.message
        );
    }
}
