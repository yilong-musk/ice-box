// SPDX-License-Identifier: GPL-3.0-or-later

//! Privileged-helper wire protocol (`docs/tun.md`).
//!
//! The contract between the app-side client
//! ([`ice_tun_sys::helper::HelperCoreCoordinator`]) and the daemon
//! (`crates/ice-helper`): host-free types, framing, and path validation. One
//! UTF-8 JSON object per line, capped at [`MAX_FRAME_BYTES`]. Threat model:
//! `docs/tun.md` ("macOS elevation", "Linux elevation").

use std::path::Path;

use serde::{Deserialize, Serialize};

use ice_types::{ErrorCode, TunError};

/// Protocol version; the daemon rejects mismatched `v` values. Bumped when
/// a command is added so an older installed daemon fails with a clear
/// version mismatch instead of a decode error.
pub const PROTOCOL_VERSION: u32 = 3;
/// Hard cap for one request or response line (16 KiB).
pub const MAX_FRAME_BYTES: usize = 16 * 1024;
/// Socket path constants used by the daemon and the client. The daemon owns
/// the well-known path (`/var/run` on macOS, `/run` on Linux); tests and dev
/// runners may override via `ICE_BOX_TUN_HELPER_SOCKET`.
pub const DEFAULT_SOCKET_PATH: &str = crate::install_paths::SOCKET_PATH;
/// Hard cap on `SetDns` server count (defence in depth while allowing hosts
/// with many pre-existing corporate or ISP resolvers to restore cleanly).
pub const MAX_DNS_SERVERS: usize = 16;
/// File name, inside the app data dir, of the session the helper published
/// for the last successful `Start`. The next process reads it so it can
/// `Stop` that core. The helper is the only writer. Mode `0600`.
pub const CORE_SESSION_FILE: &str = "helper-core-session";

/// A core session is 32 lowercase hex characters (16 random bytes). The
/// helper mints one at `Start` and `Stop` must repeat it while that core is
/// still running.
pub fn is_core_session(session: &str) -> bool {
    session.len() == 32
        && session
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Commands the helper accepts (`docs/tun.md`: narrow surface, nothing else).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum HelperCommand {
    /// Liveness + auth probe; returns the running pid, if any.
    Status,
    /// Start the core with the given config path (must be inside the
    /// installed data directory). The helper mints a session, publishes it,
    /// and returns it with the spawned pid.
    Start { config: String },
    /// Stop the core (TERM→KILL grace). While that core is still running,
    /// `session` must be the one `Start` stored; a missing or different
    /// session is rejected and the core stays up. With no live child the
    /// daemon still reclaims an orphan from the pid file and ignores
    /// `session`, because a restarted daemon no longer has it.
    Stop {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    /// Set the system DNS servers of one named network service. An empty
    /// `servers` list clears the per-service DNS override ("Empty"), which
    /// restores the DHCP-assigned resolvers.
    SetDns {
        service: String,
        servers: Vec<String>,
    },
    /// Truncate the helper's fixed core log in place (same inode) and drop
    /// rotated siblings. The path is the daemon's installed `CORE_LOG_DEST`,
    /// never a client-supplied path, so a same-user client cannot aim the
    /// write at an arbitrary file.
    TruncateCoreLog,
}

/// Validate the service name the `SetDns` command may target. The daemon
/// passes argv elements directly (never a shell). Rejects leading `-` (CLI
/// option confusion), control characters, and shell metacharacters while
/// allowing real macOS service names (parentheses, apostrophes, localized text).
pub fn validate_dns_service(service: &str) -> Result<(), TunError> {
    if service.is_empty()
        || service.len() > 128
        || service.starts_with('-')
        || !service.chars().all(|c| {
            !c.is_control()
                && (c.is_alphanumeric()
                    || matches!(
                        c,
                        ' ' | '.' | '_' | '-' | '/' | '(' | ')' | '\'' | ',' | '+' | ':'
                    ))
        })
    {
        return Err(TunError::new(
            ErrorCode::TunInvalidArgument,
            format!("invalid dns service name: {service:?}"),
        ));
    }
    Ok(())
}

/// Stricter service-name validation for Linux `SetDns`: only `"resolv.conf"`
/// or a valid single-component Linux interface name (`<= 15` bytes, no path
/// separators or leading `-`).
pub fn validate_linux_dns_service(service: &str) -> Result<(), TunError> {
    if service == "resolv.conf" {
        return Ok(());
    }
    let bytes = service.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= 15
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    if !valid {
        return Err(TunError::new(
            ErrorCode::TunInvalidArgument,
            format!("invalid linux dns service name: {service:?}"),
        ));
    }
    Ok(())
}

/// Validate a DNS server value: must be an IPv4 or IPv6 literal.
pub fn validate_dns_server(server: &str) -> Result<(), TunError> {
    if server.parse::<std::net::IpAddr>().is_err() {
        return Err(TunError::new(
            ErrorCode::TunInvalidArgument,
            format!("invalid dns server: {server:?}"),
        ));
    }
    Ok(())
}

/// Validate a complete `SetDns` payload. An empty `servers` list is accepted:
/// it is the documented way to clear the override and restore DHCP resolvers.
pub fn validate_set_dns(service: &str, servers: &[String]) -> Result<(), TunError> {
    validate_dns_service(service)?;
    if servers.len() > MAX_DNS_SERVERS {
        return Err(TunError::new(
            ErrorCode::TunInvalidArgument,
            format!(
                "at most {MAX_DNS_SERVERS} dns servers allowed, got {}",
                servers.len()
            ),
        ));
    }
    for server in servers {
        validate_dns_server(server)?;
    }
    Ok(())
}

/// One client request frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperRequest {
    pub v: u32,
    /// Per-installation token; daemon compares constant-time.
    pub token: String,
    #[serde(flatten)]
    pub command: HelperCommand,
}

/// One daemon response frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Stable `tun.*` code on failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Session stored by a successful `Start`. Absent on every other command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

impl HelperResponse {
    pub fn ok(pid: Option<u32>) -> Self {
        Self {
            ok: true,
            pid,
            code: None,
            message: None,
            session: None,
        }
    }

    pub fn started(pid: u32, session: String) -> Self {
        Self {
            ok: true,
            pid: Some(pid),
            code: None,
            message: None,
            session: Some(session),
        }
    }

    pub fn err(err: &TunError) -> Self {
        Self {
            ok: false,
            pid: None,
            code: Some(err.code.as_str().to_string()),
            message: Some(err.message.clone()),
            session: None,
        }
    }

    /// Map a failure frame back to a `TunError`.
    pub fn into_error(self) -> Option<TunError> {
        if self.ok {
            return None;
        }
        let code = ErrorCode::from_tun_wire(self.code.as_deref());
        Some(TunError::new(
            code,
            self.message.unwrap_or_else(|| code.as_str().to_string()),
        ))
    }
}

/// Serialize a request frame (single line, no trailing newline).
pub fn encode_request(req: &HelperRequest) -> Result<Vec<u8>, TunError> {
    let line = serde_json::to_string(req)
        .map_err(|e| TunError::new(ErrorCode::TunApplyFailed, format!("encode request: {e}")))?;
    if line.len() > MAX_FRAME_BYTES {
        return Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("request frame exceeds {MAX_FRAME_BYTES} bytes"),
        ));
    }
    Ok(line.into_bytes())
}

/// Parse one response frame (with or without trailing `\r`/`\n`).
pub fn decode_response(line: &[u8]) -> Result<HelperResponse, TunError> {
    let trimmed_bytes = match line.strip_suffix(b"\r\n") {
        Some(b) => b,
        None => line
            .strip_suffix(b"\n")
            .or_else(|| line.strip_suffix(b"\r"))
            .unwrap_or(line),
    };
    if trimmed_bytes.len() > MAX_FRAME_BYTES {
        return Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("response frame exceeds {MAX_FRAME_BYTES} bytes"),
        ));
    }
    let trimmed = std::str::from_utf8(trimmed_bytes)
        .map_err(|_| TunError::new(ErrorCode::TunApplyFailed, "response is not UTF-8"))?;
    serde_json::from_str(trimmed)
        .map_err(|e| TunError::new(ErrorCode::TunApplyFailed, format!("decode response: {e}")))
}

/// Validate the `config` path a client wants the helper to start:
///
/// - must be absolute;
/// - must canonicalize to a regular file inside the daemon's data directory
///   (the root of the app data dir the helper was installed with).
///
/// Both paths are canonicalized so `..` / symlink escapes are rejected.
/// The comparison is prefix-based on canonical components, so
/// `DATA_DIR/config.json` passes and `DATA_DIR-other/x` does not.
pub fn validate_config_path(data_dir: &Path, config: &str) -> Result<std::path::PathBuf, TunError> {
    let config_path = std::path::Path::new(config);
    if !config_path.is_absolute() {
        return Err(TunError::new(
            ErrorCode::TunPermissionRequired,
            format!("config path must be absolute, got {config}"),
        ));
    }
    let data_canonical = data_dir.canonicalize().map_err(|e| {
        TunError::new(
            ErrorCode::TunPermissionRequired,
            format!("data dir not resolvable: {}: {e}", data_dir.display()),
        )
    })?;
    let canonical = config_path.canonicalize().map_err(|e| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("config path not resolvable: {config}: {e}"),
        )
    })?;
    let within = canonical.starts_with(&data_canonical)
        && canonical
            .strip_prefix(&data_canonical)
            .is_ok_and(|rest| !rest.as_os_str().is_empty() && !rest.starts_with(".."));
    if !within {
        return Err(TunError::new(
            ErrorCode::TunPermissionRequired,
            format!("config path must be inside the app data dir: {config}"),
        ));
    }
    if !canonical.is_file() {
        return Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("config path is not a regular file: {config}"),
        ));
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ice-helper-proto-{label}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn core_session_is_32_lowercase_hex() {
        assert!(is_core_session("0123456789abcdef0123456789abcdef"));
        assert!(!is_core_session("0123456789ABCDEF0123456789abcdef"));
        assert!(!is_core_session("0123456789abcdef"));
        assert!(!is_core_session("0123456789abcdef0123456789abcdef0"));
        assert!(!is_core_session("gggggggggggggggggggggggggggggggg"));
    }

    #[test]
    fn stop_session_roundtrips_present_or_absent() {
        for session in [None, Some("0123456789abcdef0123456789abcdef".to_string())] {
            let req = HelperRequest {
                v: PROTOCOL_VERSION,
                token: "secret".into(),
                command: HelperCommand::Stop { session },
            };
            let bytes = encode_request(&req).unwrap();
            let parsed: HelperRequest =
                serde_json::from_str(&String::from_utf8(bytes).unwrap()).unwrap();
            assert_eq!(parsed, req);
        }
    }

    #[test]
    fn request_frame_roundtrip() {
        let req = HelperRequest {
            v: PROTOCOL_VERSION,
            token: "secret".into(),
            command: HelperCommand::Start {
                config: "/data/config.json".into(),
            },
        };
        let bytes = encode_request(&req).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains('\n'));
        let parsed: HelperRequest = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, req);
    }

    #[test]
    fn response_frame_with_trailing_newline_parses() {
        let resp = HelperResponse::err(&TunError::new(ErrorCode::TunPermissionRequired, "denied"));
        let mut line = serde_json::to_string(&resp).unwrap();
        line.push('\n');
        let parsed = decode_response(line.as_bytes()).unwrap();
        assert!(!parsed.ok);
        assert_eq!(parsed.code.as_deref(), Some("tun.permission_required"));
        let err = parsed.into_error().unwrap();
        assert_eq!(err.code, ErrorCode::TunPermissionRequired);
    }

    #[test]
    fn response_ok_maps_to_pid() {
        let parsed = decode_response(br#"{"ok":true,"pid":4242}"#).unwrap();
        assert!(parsed.ok);
        assert_eq!(parsed.pid, Some(4242));
        assert!(parsed.into_error().is_none());
    }

    #[test]
    fn unknown_error_code_maps_to_apply_failed() {
        let parsed =
            decode_response(br#"{"ok":false,"code":"something.else","message":"x"}"#).unwrap();
        assert_eq!(parsed.into_error().unwrap().code, ErrorCode::TunApplyFailed);
    }

    #[test]
    fn config_rejected_maps_to_config_rejected() {
        let parsed = decode_response(
            br#"{"ok":false,"code":"tun.config_rejected","message":"/outbounds/0/type: outbound type \"tor\" is not allowed"}"#,
        )
        .unwrap();
        let err = parsed.into_error().unwrap();
        assert_eq!(err.code, ErrorCode::TunConfigRejected);
        assert!(err.message.contains("/outbounds/0/type"));
    }

    #[test]
    fn oversized_frame_is_rejected() {
        let huge = vec![b' '; MAX_FRAME_BYTES + 1];
        assert!(decode_response(&huge).is_err());
        let req = HelperRequest {
            v: PROTOCOL_VERSION,
            token: "t".into(),
            command: HelperCommand::Start {
                config: "x".repeat(MAX_FRAME_BYTES),
            },
        };
        assert!(encode_request(&req).is_err());
    }

    #[test]
    fn truncate_core_log_command_roundtrips() {
        let req = HelperRequest {
            v: PROTOCOL_VERSION,
            token: "secret".into(),
            command: HelperCommand::TruncateCoreLog,
        };
        let bytes = encode_request(&req).unwrap();
        let parsed: HelperRequest =
            serde_json::from_str(&String::from_utf8(bytes).unwrap()).unwrap();
        assert_eq!(parsed, req);
        let text = String::from_utf8(encode_request(&req).unwrap()).unwrap();
        assert!(text.contains("truncate_core_log"));
    }

    #[test]
    fn set_dns_command_roundtrips_and_validates() {
        let req = HelperRequest {
            v: PROTOCOL_VERSION,
            token: "secret".into(),
            command: HelperCommand::SetDns {
                service: "Wi-Fi".into(),
                servers: vec!["9.9.9.9".into(), "1.0.0.1".into()],
            },
        };
        let bytes = encode_request(&req).unwrap();
        let parsed: HelperRequest =
            serde_json::from_str(&String::from_utf8(bytes).unwrap()).unwrap();
        assert_eq!(parsed, req);

        let clear = HelperRequest {
            v: PROTOCOL_VERSION,
            token: "secret".into(),
            command: HelperCommand::SetDns {
                service: "Wi-Fi".into(),
                servers: vec![],
            },
        };
        let parsed: HelperRequest =
            serde_json::from_str(&String::from_utf8(encode_request(&clear).unwrap()).unwrap())
                .unwrap();
        assert_eq!(parsed, clear);

        validate_dns_service("Wi-Fi").expect("service name ok");
        validate_dns_service("USB 10/100/1000 LAN").expect("argv quoting keeps spaces safe");
        validate_dns_service("Ethernet Adapter (en4)").expect("parentheses allowed");
        validate_dns_service("Alice's iPhone").expect("apostrophe allowed");
        validate_dns_service("以太网").expect("localized macOS service name allowed");
        validate_dns_service("").expect_err("empty rejected");
        validate_dns_service("-setdnsservers").expect_err("leading dash rejected");
        validate_dns_service("a\nb").expect_err("newline breaks the frame protocol");
        validate_dns_service("Wi-Fi; rm -rf /").expect_err("shell punctuation rejected");
        validate_linux_dns_service("resolv.conf").expect("linux resolv.conf ok");
        validate_linux_dns_service("icebox0").expect("linux iface ok");
        validate_linux_dns_service("../../../root/.ssh").expect_err("path traversal rejected");
        validate_linux_dns_service("-v").expect_err("leading dash rejected");
        validate_linux_dns_service("a_very_long_iface_name").expect_err(">15 bytes rejected");
        validate_dns_server("9.9.9.9").expect("ipv4 ok");
        validate_dns_server("2001:db8::1").expect("ipv6 ok");
        validate_dns_server("not-an-ip").expect_err("hostname rejected");
        validate_dns_server("8.8.8.8 evil").expect_err("trailing junk rejected");

        validate_set_dns("Wi-Fi", &["1.1.1.1".into()]).expect("one server ok");
        validate_set_dns("Wi-Fi", &[]).expect("empty list clears DHCP override");
        let five = vec![
            "1.1.1.1".into(),
            "1.0.0.1".into(),
            "8.8.8.8".into(),
            "8.8.4.4".into(),
            "9.9.9.9".into(),
        ];
        validate_set_dns("Wi-Fi", &five).expect("five servers allowed");
        let too_many: Vec<String> = (1..=(MAX_DNS_SERVERS + 1))
            .map(|i| format!("1.1.1.{i}"))
            .collect();
        let err = validate_set_dns("Wi-Fi", &too_many).expect_err("over cap rejected");
        assert_eq!(err.code, ErrorCode::TunInvalidArgument);
        let err = validate_set_dns("Wi-Fi; rm -rf /", &["1.1.1.1".into()])
            .expect_err("metacharacter service rejected");
        assert_eq!(err.code, ErrorCode::TunInvalidArgument);
        let err = validate_set_dns("Wi-Fi", &["8.8.8.8 evil".into()])
            .expect_err("non-literal server rejected");
        assert_eq!(err.code, ErrorCode::TunInvalidArgument);
    }

    #[test]
    fn config_path_must_be_absolute_and_inside_data_dir() {
        let dir = temp_dir("cfg");
        let config = dir.join("config.json");
        fs::write(&config, b"{}").unwrap();

        // Inside the data dir: accepted.
        let canonical = validate_config_path(&dir, &config.to_string_lossy()).unwrap();
        assert_eq!(canonical, config.canonicalize().unwrap());

        // Relative path: rejected.
        let err = validate_config_path(&dir, "config.json").unwrap_err();
        assert_eq!(err.code, ErrorCode::TunPermissionRequired);

        // Missing file: rejected.
        let err = validate_config_path(&dir, &dir.join("nope.json").to_string_lossy()).unwrap_err();
        assert_eq!(err.code, ErrorCode::TunApplyFailed);

        // Outside the data dir: rejected.
        let outside = std::env::temp_dir().join("ice-helper-outside.json");
        fs::write(&outside, b"{}").unwrap();
        let err = validate_config_path(&dir, &outside.to_string_lossy()).unwrap_err();
        assert_eq!(err.code, ErrorCode::TunPermissionRequired);

        // Sibling-prefix dir must not pass (DATA_DIR-other).
        let sibling = std::env::temp_dir().join(format!(
            "{}-other",
            dir.file_name().unwrap().to_string_lossy()
        ));
        fs::create_dir_all(&sibling).unwrap();
        let in_sibling = sibling.join("config.json");
        fs::write(&in_sibling, b"{}").unwrap();
        let err = validate_config_path(&dir, &in_sibling.to_string_lossy()).unwrap_err();
        assert_eq!(err.code, ErrorCode::TunPermissionRequired);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_file(&outside);
        let _ = fs::remove_dir_all(&sibling);
    }

    #[test]
    fn symlink_escape_is_rejected() {
        #[cfg(unix)]
        {
            let dir = temp_dir("symlink");
            let outside = std::env::temp_dir().join("ice-helper-symlink-target.json");
            fs::write(&outside, b"{}").unwrap();
            let link = dir.join("escaped.json");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            let err = validate_config_path(&dir, &link.to_string_lossy()).unwrap_err();
            assert_eq!(err.code, ErrorCode::TunPermissionRequired);
            let _ = fs::remove_dir_all(&dir);
            let _ = fs::remove_file(&outside);
        }
    }
}
