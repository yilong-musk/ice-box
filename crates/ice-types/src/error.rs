// SPDX-License-Identifier: GPL-3.0-or-later

//! Unified IPC / UI error shape: `{ code, message }`.
//!
//! Codes use dotted snake_case segments. This
//! enum is the single source of truth for `core.*` / `config.*` / `proxy.*` /
//! `sub.*` / `tun.*` / `update.*` / `app.*` codes returned to the UI.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Declares [`ErrorCode`] once: the enum, its serde names, [`ErrorCode::ALL`], and
/// [`ErrorCode::as_str`] all expand from the same list, and a const assertion
/// rejects duplicate codes at compile time.
macro_rules! error_codes {
    ($($variant:ident => $code:literal,)+) => {
        /// Stable error codes returned to the UI.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum ErrorCode {
            $(#[serde(rename = $code)] $variant,)+
        }

        impl ErrorCode {
            /// Every variant, in declaration order.
            pub const ALL: &'static [ErrorCode] = &[$(Self::$variant,)+];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $code,)+
                }
            }
        }

        const _: () = assert!(
            codes_are_unique(&[$($code,)+]),
            "duplicate ErrorCode string"
        );
    };
}

const fn str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn codes_are_unique(codes: &[&str]) -> bool {
    let mut i = 0;
    while i < codes.len() {
        let mut j = i + 1;
        while j < codes.len() {
            if str_eq(codes[i], codes[j]) {
                return false;
            }
            j += 1;
        }
        i += 1;
    }
    true
}

error_codes! {
    CoreNotFound => "core.not_found",
    CoreSpawnFailed => "core.spawn_failed",
    CoreHealthcheckFailed => "core.healthcheck_failed",
    CoreInvalidState => "core.invalid_state",
    CoreAdoptRejected => "core.adopt_rejected",
    CoreApiFailed => "core.api_failed",
    ConfigEmptyOutbounds => "config.empty_outbounds",
    ConfigInvalid => "config.invalid",
    ProxyApplyFailed => "proxy.apply_failed",
    ProxyApplyFailedCoreReloaded => "proxy.apply_failed_core_reloaded",
    ProxyRestoreFailed => "proxy.restore_failed",
    ProxyBackupCorrupt => "proxy.backup_corrupt",
    SettingsReset => "settings.reset",
    LogsOversized => "logs.oversized",
    SubFetchFailed => "sub.fetch_failed",
    SubUnknownFormat => "sub.unknown_format",
    SubParseFailed => "sub.parse_failed",
    SubEmpty => "sub.empty",
    SubNotFound => "sub.not_found",
    SubIo => "sub.io",
    LockPoisoned => "app.lock_poisoned",
    AutostartFailed => "app.autostart_failed",
    TunNotSupported => "tun.not_supported",
    TunPermissionRequired => "tun.permission_required",
    TunApplyFailed => "tun.apply_failed",
    TunRestoreFailed => "tun.restore_failed",
    TunHealthcheckFailed => "tun.healthcheck_failed",
    TunRecoveryRequired => "tun.recovery_required",
    TunInvalidArgument => "tun.invalid_argument",
    TunConfigRejected => "tun.config_rejected",
    TunHelperStale => "tun.helper_stale",
    TunHelperSessionMismatch => "tun.helper_session_mismatch",
    TunHelperInstallFailed => "tun.helper_install_failed",
    TunHelperInstallCancelled => "tun.helper_install_cancelled",
    TunHelperNotReady => "tun.helper_not_ready",
    TunElevationCancelled => "tun.elevation_cancelled",
    TunElevationRequiresAdmin => "tun.elevation_requires_admin",
    UpdateCheckFailed => "update.check_failed",
    UpdateFeedUnavailable => "update.feed_unavailable",
    UpdateInstallFailed => "update.install_failed",
    UpdateDisabled => "update.disabled",
}

impl ErrorCode {
    /// Frontend `t()` key (`error.{as_str}`), matching `apps/desktop` catalogues.
    pub fn message_key(self) -> String {
        format!("error.{}", self.as_str())
    }

    pub fn ui_message(self) -> crate::UiMessage {
        crate::UiMessage::new(self.message_key())
    }

    pub fn ui_message_detail(self, detail: impl Into<String>) -> crate::UiMessage {
        self.ui_message().with("detail", detail)
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error payload for Tauri commands and shared crate failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppError {
    pub code: String,
    pub message: String,
}

impl AppError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code: code.as_str().to_string(),
            message: message.into(),
        }
    }

    /// Same as [`Self::new`]. The `ErrorCode` argument is what stops new
    /// string-literal codes from compiling.
    pub fn with_code(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(code, message)
    }

    pub fn is_code(&self, code: ErrorCode) -> bool {
        self.code == code.as_str()
    }

    /// `error.{code}` plus the technical `message` as `detail`.
    pub fn ui_message(&self) -> crate::UiMessage {
        crate::UiMessage::new(format!("error.{}", self.code)).with("detail", self.message.clone())
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AppError {}

/// TUN subsystem error. `code` is always a `tun.*` [`ErrorCode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunError {
    pub code: ErrorCode,
    pub message: String,
}

impl TunError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for TunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for TunError {}

impl From<ErrorCode> for TunError {
    fn from(code: ErrorCode) -> Self {
        Self::new(code, code.as_str())
    }
}

impl From<TunError> for AppError {
    fn from(err: TunError) -> Self {
        AppError::new(err.code, err.message)
    }
}

impl From<std::io::Error> for TunError {
    fn from(err: std::io::Error) -> Self {
        Self::new(ErrorCode::TunApplyFailed, format!("io: {err}"))
    }
}

impl From<serde_json::Error> for TunError {
    fn from(err: serde_json::Error) -> Self {
        Self::new(ErrorCode::TunApplyFailed, format!("json: {err}"))
    }
}

impl ErrorCode {
    /// Parse a `tun.*` wire code; unknown values map to apply-failed.
    pub fn from_tun_wire(code: Option<&str>) -> Self {
        match code {
            Some(raw) if raw.starts_with("tun.") => Self::ALL
                .iter()
                .copied()
                .find(|c| c.as_str() == raw)
                .unwrap_or(Self::TunApplyFailed),
            _ => Self::TunApplyFailed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_error_serde_roundtrip_has_code_and_message() {
        let err = AppError::new(ErrorCode::CoreNotFound, "missing sing-box binary");
        let json = serde_json::to_value(&err).expect("serialize");
        assert_eq!(json["code"], "core.not_found");
        assert_eq!(json["message"], "missing sing-box binary");

        let back: AppError = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back.code, "core.not_found");
        assert_eq!(back.message, "missing sing-box binary");
    }

    #[test]
    fn error_code_strings_are_stable_snake_case() {
        let samples = [
            (ErrorCode::CoreHealthcheckFailed, "core.healthcheck_failed"),
            (ErrorCode::ConfigEmptyOutbounds, "config.empty_outbounds"),
            (ErrorCode::SubUnknownFormat, "sub.unknown_format"),
            (ErrorCode::ProxyRestoreFailed, "proxy.restore_failed"),
            (
                ErrorCode::ProxyApplyFailedCoreReloaded,
                "proxy.apply_failed_core_reloaded",
            ),
            (ErrorCode::LockPoisoned, "app.lock_poisoned"),
            (ErrorCode::CoreAdoptRejected, "core.adopt_rejected"),
            (ErrorCode::CoreApiFailed, "core.api_failed"),
            (ErrorCode::SubNotFound, "sub.not_found"),
            (ErrorCode::SubIo, "sub.io"),
            (ErrorCode::TunNotSupported, "tun.not_supported"),
            (ErrorCode::TunRecoveryRequired, "tun.recovery_required"),
            (ErrorCode::TunHelperStale, "tun.helper_stale"),
            (ErrorCode::UpdateCheckFailed, "update.check_failed"),
        ];

        for (code, expected) in samples {
            assert_eq!(code.as_str(), expected);
            let via_enum = serde_json::to_string(&code).expect("serialize ErrorCode");
            assert_eq!(via_enum, format!("\"{expected}\""));
            let decoded: ErrorCode =
                serde_json::from_str(&via_enum).expect("deserialize ErrorCode");
            assert_eq!(decoded, code);
            assert_eq!(decoded.as_str(), expected);
        }
    }

    #[test]
    fn from_tun_wire_keeps_helper_and_elevation_codes() {
        assert_eq!(
            ErrorCode::from_tun_wire(Some("tun.helper_install_failed")),
            ErrorCode::TunHelperInstallFailed
        );
        assert_eq!(
            ErrorCode::from_tun_wire(Some("tun.helper_install_cancelled")),
            ErrorCode::TunHelperInstallCancelled
        );
        assert_eq!(
            ErrorCode::from_tun_wire(Some("tun.elevation_cancelled")),
            ErrorCode::TunElevationCancelled
        );
        assert_eq!(
            ErrorCode::from_tun_wire(Some("tun.elevation_requires_admin")),
            ErrorCode::TunElevationRequiresAdmin
        );
        assert_eq!(
            ErrorCode::from_tun_wire(Some("tun.helper_stale")),
            ErrorCode::TunHelperStale
        );
        assert_eq!(
            ErrorCode::from_tun_wire(Some("not-a-tun-code")),
            ErrorCode::TunApplyFailed
        );
    }
}
