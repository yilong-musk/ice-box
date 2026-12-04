// SPDX-License-Identifier: GPL-3.0-or-later

//! TUN capture platform boundary (`docs/tun.md`).
//!
//! Owns the mutation journal, the platform backend contract, and the
//! startup/watchdog recovery driver. It performs no OS mutation itself:
//! backends do, recording every journaled boundary. System-proxy backup data is
//! never reused for TUN state.
//!
//! Host-free tests cover the journal, contract, fake backend, and recovery
//! idempotence. Without a helper or the dev `sudo` opt-in,
//! `DeferredCoreCoordinator` fails cleanly with `tun.permission_required`.

use std::path::PathBuf;

pub mod backend;
pub mod coordinator;
pub mod error;
pub mod fake;
#[cfg(unix)]
pub mod helper;
pub use ice_tun_helper_proto as helper_protocol;
pub use ice_tun_helper_proto::install_paths;
pub use ice_tun_journal as journal;
pub mod linux;
pub mod macos;
pub mod recovery;
pub mod routes;
pub mod unsupported;
pub mod windows;

pub use backend::{
    unsupported_capability, AppliedTun, PreparedTun, RecoveryOutcome, TunBackend, TunCapability,
    TunConfig, TunHealth, TunStack,
};
#[cfg(target_os = "windows")]
pub use coordinator::{
    current_user_is_local_admin, current_user_sid_string, process_is_elevated, run_elevated_wait,
    signal_tun_stop_event,
};
pub use coordinator::{
    quote_windows_args, schtasks_command_line, tun_task_exists, tun_task_has_pin,
    tun_task_pin_matches, tun_task_xml_create_args, write_tun_task_xml, CoreCoordinator,
    DeferredCoreCoordinator, SudoCoreCoordinator, TUN_TASK_NAME,
};
pub use error::{ErrorCode, TunError};
pub use ice_tun_pin::{
    format_tun_task_pin, program_data_dir, program_files_dir, protected_bin_dir,
    protected_core_log_path, protected_install_error_path, protected_pidfile_path,
    read_last_tun_install_error, sha256_of_file, TUN_STOP_EVENT_NAME,
};
pub use journal::{steps, CidrRecord, DnsSnapshot, JournalState, RouteRecord, TunJournal};
pub use linux::{
    classify_dns_mode, is_linux_virtual_interface, linux_outbound_interface_is_safe,
    linux_tun_interface_name_valid, LinuxDnsMode, LinuxHost, LinuxInterfaceState, LinuxTunBackend,
    ProcessLinuxHost, LINUX_RESOLV_CONF_SERVICE, LINUX_TUN_PREFIX,
};
pub use macos::{
    is_tunnel_interface, outbound_interface_is_safe, pin_outbound_interface,
    plausible_pin_interface_name, utun_index, MacInterfaceState, MacOsHost, MacosTunBackend,
    ProcessMacOsHost,
};
pub use recovery::RecoveryDriver;
pub use unsupported::UnsupportedTunBackend;
pub use windows::{
    ProcessWindowsHost, WindowsHost, WindowsInterfaceState, WindowsTunBackend, DEFAULT_WINTUN_NAME,
};

/// Create the platform backend selected for this host (`docs/tun.md`).
///
/// A platform without a green gate gets a fail-closed backend reporting
/// `supported=false`, so a TUN transition is never attempted there.
///
/// On macOS the `ICE_BOX_TUN_DEV_SUDO` opt-in wins, then an installed and
/// authorized helper, then `DeferredCoreCoordinator` with
/// `tun.permission_required` and no OS mutation.
pub fn create_backend(
    owner_token: &str,
    config_path: PathBuf,
    binary: Option<PathBuf>,
    log_path: PathBuf,
) -> Box<dyn TunBackend + Send> {
    #[cfg(target_os = "macos")]
    {
        let coordinator = unix_coordinator(&config_path, binary, log_path);
        Box::new(MacosTunBackend::new(
            owner_token,
            Box::new(ProcessMacOsHost),
            coordinator,
            config_path,
        ))
    }
    #[cfg(target_os = "windows")]
    {
        // Without a bundled binary every transition fails closed at
        // `tun.permission_required` (no OS mutation). The scheduled task is
        // preferred when it and the launcher exist, so nothing prompts for
        // elevation; otherwise the UAC relaunch runner is the fallback.
        let coordinator: Box<dyn CoreCoordinator + Send> = match binary {
            Some(binary) => {
                let task_coordinator = (|| {
                    let launcher = binary.parent()?.join("ice-tun-launcher.exe");
                    if !launcher.is_file() {
                        return None;
                    }
                    let pidfile =
                        ice_tun_pin::protected_pidfile_path(&ice_tun_pin::program_data_dir());
                    let coordinator =
                        crate::coordinator::TaskCoreCoordinator::new(launcher, pidfile);
                    if crate::coordinator::tun_task_exists() {
                        Some(coordinator)
                    } else {
                        None
                    }
                })();
                match task_coordinator {
                    Some(coordinator) => Box::new(coordinator),
                    None => Box::new(crate::coordinator::WindowsElevatedCoreCoordinator::new(
                        binary, log_path,
                    )),
                }
            }
            None => {
                tracing::warn!(
                    "no sing-box binary was resolved; Windows TUN transitions stay fail-closed"
                );
                Box::new(DeferredCoreCoordinator)
            }
        };
        Box::new(WindowsTunBackend::new(
            owner_token,
            Box::new(ProcessWindowsHost),
            coordinator,
            config_path,
        ))
    }
    #[cfg(target_os = "linux")]
    {
        let coordinator = unix_coordinator(&config_path, binary, log_path);
        Box::new(LinuxTunBackend::new(
            owner_token,
            Box::new(ProcessLinuxHost),
            coordinator,
            config_path,
        ))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        // The parameters feed only the platform backends; drop them here so
        // the platform gate branch stays warn-free on every other host.
        let _ = (owner_token, config_path, binary, log_path);
        let reason = "tun.unsupportedPlatform";
        Box::new(UnsupportedTunBackend::new(reason))
    }
}

/// Elevated core stdout/stderr: macOS/Linux helper log, or the Windows
/// ProgramData run-dir log. `None` on platforms with no privileged core log.
pub fn elevated_core_log_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        Some(ice_tun_pin::protected_core_log_path(
            &ice_tun_pin::program_data_dir(),
        ))
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        Some(PathBuf::from(install_paths::CORE_LOG_DEST))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        None
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn unix_coordinator(
    config_path: &std::path::Path,
    binary: Option<PathBuf>,
    log_path: PathBuf,
) -> Box<dyn CoreCoordinator + Send> {
    if dev_sudo_runner_enabled() {
        match binary {
            Some(binary) => Box::new(SudoCoreCoordinator::new(binary, log_path)),
            None => {
                tracing::warn!(
                    "ICE_BOX_TUN_DEV_SUDO is set but no sing-box binary was resolved; TUN transitions stay fail-closed"
                );
                Box::new(DeferredCoreCoordinator)
            }
        }
    } else if let Some(helper) = helper_coordinator(config_path) {
        helper
    } else {
        Box::new(DeferredCoreCoordinator)
    }
}

/// Try to build the privileged-helper coordinator for `config_path`'s data
/// dir. Returns `None` (fail-closed, no OS mutation) when the helper is not
/// installed, not authorized, or unreachable. If the socket connects and only
/// the short `Status` probe times out, still wire [`HelperCoreCoordinator`] so
/// subsequent `Stop`/`Start` calls can wait out the full IPC bound.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn helper_coordinator(config_path: &std::path::Path) -> Option<Box<dyn CoreCoordinator + Send>> {
    let data_dir = config_path.parent()?;
    let socket = crate::helper::helper_socket_path();
    let token = crate::helper::helper_token(data_dir).ok()?;
    match crate::helper::probe_helper_bounded(&socket, &token) {
        crate::helper::HelperProbeOutcome::Authorized => {
            tracing::info!(socket = %socket.display(), "privileged helper authorized; using it for elevated core runs");
            Some(Box::new(crate::helper::HelperCoreCoordinator::new(
                socket,
                token,
                data_dir.to_path_buf(),
            )))
        }
        crate::helper::HelperProbeOutcome::BusyTimeout => {
            tracing::warn!(
                socket = %socket.display(),
                "privileged helper Status probe timed out while daemon was busy; wiring helper coordinator with full IPC timeouts"
            );
            Some(Box::new(crate::helper::HelperCoreCoordinator::new(
                socket,
                token,
                data_dir.to_path_buf(),
            )))
        }
        crate::helper::HelperProbeOutcome::Unavailable => {
            tracing::warn!(
                socket = %socket.display(),
                "privileged helper not reachable; TUN transitions fail closed with tun.permission_required"
            );
            None
        }
    }
}

/// Dev-only opt-in for the `sudo` runner (macOS live tests).
/// Set `ICE_BOX_TUN_DEV_SUDO=1` to run the macOS native TUN path with
/// a cached root credential instead of the installed privileged helper.
/// Anything else (unset, empty, `0`) keeps the fail-closed deferred runner:
/// no OS mutation happens without an explicit opt-in.
pub fn dev_sudo_runner_enabled() -> bool {
    std::env::var("ICE_BOX_TUN_DEV_SUDO")
        .map(|value| !value.is_empty() && value != "0")
        .unwrap_or(false)
}
