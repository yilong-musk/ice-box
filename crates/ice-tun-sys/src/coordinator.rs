// SPDX-License-Identifier: GPL-3.0-or-later

//! Core coordination for the native sing-box ownership path (`docs/tun.md`).
//!
//! macOS elevation (`docs/tun.md`): adapter creation, address assignment, and route
//! installation are privileged, so the bundled sing-box must run elevated.
//! Production uses the privileged helper daemon (installed once via
//! launchd); a `sudo` wrapper is dev-only. `ice-tun-sys` never spawns the
//! core itself (the capture backend stays independent of `ice-core`); the
//! orchestration layer injects a `CoreCoordinator` that runs the core as
//! root, and sing-box owns the adapter / addresses / routes.

#[cfg(unix)]
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::error::{ErrorCode, TunError};

/// Coordinates the elevated sing-box process for the native path. The
/// coordinator is the *only* thing that can start / stop the core; the
/// backend journals and verifies what sing-box owns.
pub trait CoreCoordinator {
    /// Start the core with the given runtime config (elevated) and return the
    /// spawned process id. Returns once the core is up and the TUN adapter
    /// exists. `PermissionRequired` when elevation is missing; never retried
    /// automatically.
    fn start_with_config(&mut self, config_path: &Path) -> Result<u32, TunError>;

    /// Stop the core (SIGTERM; sing-box removes its routes and interface).
    /// Idempotent: OK when the core is already stopped.
    fn stop(&mut self) -> Result<(), TunError>;

    /// Set the DNS servers of one named network service (elevated; macOS
    /// `networksetup`). An empty `servers` list clears the override so the
    /// service falls back to its DHCP resolvers. Implementations must run
    /// the command with an argv list — never a shell.
    fn set_dns(&mut self, service: &str, servers: &[String]) -> Result<(), TunError>;
}

/// Fail-closed coordinator used when no privileged runner is available.
/// A TUN transition fails cleanly with `tun.permission_required` and no OS
/// mutation happens until the helper is installed or the dev sudo path is
/// opted in.
#[derive(Debug, Default)]
pub struct DeferredCoreCoordinator;

impl CoreCoordinator for DeferredCoreCoordinator {
    fn start_with_config(&mut self, _config_path: &Path) -> Result<u32, TunError> {
        Err(TunError::new(
            ErrorCode::TunPermissionRequired,
            "privileged sing-box runner is not available: install and authorize the helper, or use the dev sudo path",
        ))
    }

    fn stop(&mut self) -> Result<(), TunError> {
        Ok(())
    }

    fn set_dns(&mut self, _service: &str, _servers: &[String]) -> Result<(), TunError> {
        Err(TunError::new(
            ErrorCode::TunPermissionRequired,
            "privileged DNS mutation is not available (no elevated runner): install and authorize the helper, or use the dev sudo path",
        ))
    }
}

/// Dev-only elevated runner (macOS live tests).
///
/// Runs the bundled core as root through `sudo -n` so the native path can be
/// exercised without the installed helper; `create_backend` wires it only when
/// `ICE_BOX_TUN_DEV_SUDO` is set. `sudo -n` never prompts, so without a cached
/// credential the transition fails with `tun.permission_required` before any OS
/// mutation. `stop` also goes through `sudo`, because a non-root shell cannot
/// signal a root-owned process.
pub struct SudoCoreCoordinator {
    binary: PathBuf,
    log_path: PathBuf,
    pid: Option<u32>,
    launcher_pid: Option<u32>,
    /// Keep the sudo child handle so it can be reaped after the root core
    /// exits. A liveness probe alone cannot distinguish a stale monitor
    /// process from the actual sing-box process on macOS.
    child: Option<Child>,
}

/// How long a freshly spawned elevated core must stay alive before we hand
/// off to adapter / health probes. Config and bind crashes usually exit in
/// this window; sleeping a multi-second “still running” delay only slowed
/// the success path (the backend already waits for the adapter).
const STARTUP_CRASH_WINDOW: Duration = Duration::from_millis(100);
const LIVENESS_POLL: Duration = Duration::from_millis(100);
/// Bounded wait for the scheduled-task launcher to write the handshake pid
/// after `schtasks /Run` (Task Scheduler dispatch can be slow).
#[cfg(target_os = "windows")]
const TASK_PIDFILE_WAIT: Duration = Duration::from_secs(20);
/// Bounded wait for the root-owned core to die after SIGTERM, then SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(5);
const KILL_GRACE: Duration = Duration::from_secs(2);

/// Sibling of the user `config.json` used by Linux unit tests. Production
/// helper/launcher and the macOS/Windows elevated runners write into a
/// root/admin-owned run dir instead.
#[cfg(not(any(windows, target_os = "macos")))]
fn sibling_elevated_config(user_path: &Path) -> PathBuf {
    user_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".elevated-config.json")
}

fn elevated_config_dest(user_path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let _ = user_path;
        ice_tun_pin::protected_private_dir(&ice_tun_pin::program_data_dir()).join("config.json")
    }
    #[cfg(target_os = "macos")]
    {
        let _ = user_path;
        PathBuf::from(ice_tun_helper_proto::install_paths::CORE_RUN_DIR).join("config.json")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        sibling_elevated_config(user_path)
    }
}

fn write_sanitized_elevated_config(
    user_path: &Path,
    dest: &Path,
    log_path: &Path,
    resources_dir: Option<&Path>,
) -> Result<(), TunError> {
    let data_dir = user_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let raw = ice_config_guard::read_config_file(user_path).map_err(|err| {
        let code = if err.message.contains("open config")
            || err.message.contains("read config")
            || err.message.contains("stat config")
        {
            ErrorCode::TunApplyFailed
        } else {
            ErrorCode::TunConfigRejected
        };
        TunError::new(code, err.to_string())
    })?;
    let mut cfg: serde_json::Value = serde_json::from_slice(&raw).map_err(|err| {
        TunError::new(
            ErrorCode::TunConfigRejected,
            format!("config is not JSON: {err}"),
        )
    })?;
    #[cfg(target_os = "macos")]
    if dest.starts_with(ice_tun_helper_proto::install_paths::CORE_RUN_DIR) {
        return persist_sanitised_config_via_sudo(dest, log_path, data_dir, &mut cfg);
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("create sanitised config dir {}: {err}", parent.display()),
            )
        })?;
        #[cfg(windows)]
        {
            reject_reparse_point(parent)?;
            restrict_users_none_acl_object(parent, true)?;
        }
    }
    #[cfg(windows)]
    {
        if std::fs::symlink_metadata(dest).is_ok() {
            reject_reparse_point(dest)?;
        }
        if let Some(staging) = dest.parent().map(|p| p.join("rule-sets")) {
            if std::fs::symlink_metadata(&staging).is_ok() {
                reject_reparse_point(&staging)?;
            }
        }
    }
    let ctx = ice_config_guard::GuardContext {
        data_dir: data_dir.clone(),
        resources_dir: resources_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| data_dir.clone()),
        log_output: Some(log_path.to_path_buf()),
        cache_file_path: Some(dest.with_file_name("elevated-cache.db")),
        rule_set_staging_dir: dest.parent().map(|p| p.join("rule-sets")),
    };
    ice_config_guard::sanitize_for_elevated_core(&mut cfg, &ctx)
        .map_err(|err| TunError::new(ErrorCode::TunConfigRejected, err.to_string()))?;
    let bytes = serde_json::to_vec(&cfg).map_err(|err| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("encode sanitised config: {err}"),
        )
    })?;
    std::fs::write(dest, bytes).map_err(|err| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("write sanitised config {}: {err}", dest.display()),
        )
    })?;
    restrict_sanitised_config_permissions(dest)
}

fn restrict_sanitised_config_permissions(dest: &Path) -> Result<(), TunError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o600)).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("chmod sanitised config {}: {err}", dest.display()),
            )
        })?;
        if let Some(staging) = dest.parent().map(|p| p.join("rule-sets")) {
            if staging.is_dir() {
                std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o700))
                    .map_err(|err| {
                        TunError::new(
                            ErrorCode::TunApplyFailed,
                            format!("chmod rule_set staging {}: {err}", staging.display()),
                        )
                    })?;
            }
        }
    }
    #[cfg(windows)]
    {
        reject_reparse_point(dest)?;
        restrict_users_none_acl(dest, false)?;
        if let Some(staging) = dest.parent().map(|p| p.join("rule-sets")) {
            if let Ok(meta) = std::fs::symlink_metadata(&staging) {
                if is_windows_reparse_point(&meta) {
                    return Err(TunError::new(
                        ErrorCode::TunApplyFailed,
                        format!("refusing to lock reparse point {}", staging.display()),
                    ));
                }
                if meta.is_dir() {
                    restrict_users_none_acl(&staging, true)?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn is_windows_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(windows)]
fn reject_reparse_point(path: &Path) -> Result<(), TunError> {
    let meta = std::fs::symlink_metadata(path).map_err(|err| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("stat {}: {err}", path.display()),
        )
    })?;
    if is_windows_reparse_point(&meta) {
        return Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("refusing to use reparse point {}", path.display()),
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn restrict_users_none_acl(path: &Path, directory: bool) -> Result<(), TunError> {
    restrict_users_none_acl_object(path, directory)?;
    if directory {
        restrict_users_none_acl_children(path)?;
    }
    Ok(())
}

/// Lock one object. Directory grants stay inheritable; file grants are
/// `SYSTEM:F` / `Administrators:F` without `(OI)(CI)` or `/T` — see
/// [`ice_tun_pin::icacls_reset_inheritance_args`].
#[cfg(windows)]
fn restrict_users_none_acl_object(path: &Path, directory: bool) -> Result<(), TunError> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let icacls = ice_tun_pin::system32_tool("icacls.exe");
    let mut reset = Command::new(&icacls);
    reset
        .arg(path)
        .args(ice_tun_pin::icacls_reset_inheritance_args())
        .arg("/L");
    run_hidden_ok(&mut reset, CREATE_NO_WINDOW).map_err(|_| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("reset ACL on {}: failed", path.display()),
        )
    })?;
    let grant_args = ice_tun_pin::icacls_grant_protected_args(
        directory,
        ice_tun_pin::ProtectedUsersAccess::None,
    );
    let mut grant = Command::new(&icacls);
    grant.arg(path).args(&grant_args).arg("/L");
    run_hidden_ok(&mut grant, CREATE_NO_WINDOW).map_err(|_| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("restrict ACL on {}: failed", path.display()),
        )
    })
}

#[cfg(windows)]
fn restrict_users_none_acl_children(dir: &Path) -> Result<(), TunError> {
    reject_reparse_point(dir)?;
    let entries = std::fs::read_dir(dir).map_err(|err| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("list rule_set staging {}: {err}", dir.display()),
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("list rule_set staging {}: {err}", dir.display()),
            )
        })?;
        let child = entry.path();
        let meta = std::fs::symlink_metadata(&child).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("stat {}: {err}", child.display()),
            )
        })?;
        if is_windows_reparse_point(&meta) {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("refusing to lock reparse point {}", child.display()),
            ));
        }
        if meta.is_dir() {
            restrict_users_none_acl(&child, true)?;
        } else {
            restrict_users_none_acl_object(&child, false)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn run_hidden_ok(cmd: &mut Command, creation_flags: u32) -> Result<(), ()> {
    use std::os::windows::process::CommandExt;
    match cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(creation_flags)
        .status()
    {
        Ok(status) if status.success() => Ok(()),
        _ => Err(()),
    }
}

/// Rewrite staged `rule_set` paths from a user-writable temp tree onto the
/// root-owned run dir so the elevated core never opens the temp copies.
#[cfg(any(target_os = "macos", test))]
fn remap_staged_rule_set_paths(
    cfg: &mut serde_json::Value,
    from_staging: &Path,
    to_staging: &Path,
) -> Result<(), TunError> {
    let Some(sets) = cfg
        .pointer_mut("/route/rule_set")
        .and_then(|v| v.as_array_mut())
    else {
        return Ok(());
    };
    if sets.is_empty() {
        return Ok(());
    }
    let from_canon = from_staging.canonicalize().map_err(|err| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!(
                "canonicalise temp rule_set staging {}: {err}",
                from_staging.display()
            ),
        )
    })?;
    for obj in sets {
        let Some(map) = obj.as_object_mut() else {
            continue;
        };
        let Some(path_str) = map.get("path").and_then(|v| v.as_str()).map(str::to_string) else {
            continue;
        };
        let rel = Path::new(&path_str)
            .strip_prefix(&from_canon)
            .map_err(|_| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("staged rule_set path {path_str} is outside temp staging"),
                )
            })?;
        map.insert(
            "path".to_string(),
            serde_json::Value::String(to_staging.join(rel).to_string_lossy().into_owned()),
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn persist_sanitised_config_via_sudo(
    dest: &Path,
    log_path: &Path,
    data_dir: PathBuf,
    cfg: &mut serde_json::Value,
) -> Result<(), TunError> {
    let tmp = make_user_staging_dir()?;
    let result = persist_sanitised_config_via_sudo_inner(dest, log_path, data_dir, cfg, &tmp);
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

#[cfg(target_os = "macos")]
fn make_user_staging_dir() -> Result<PathBuf, TunError> {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!(
        "ice-box-elevated-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).map_err(|err| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("create temp sanitised config dir {}: {err}", dir.display()),
        )
    })?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(|err| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("chmod temp sanitised config dir {}: {err}", dir.display()),
        )
    })?;
    Ok(dir)
}

#[cfg(target_os = "macos")]
fn persist_sanitised_config_via_sudo_inner(
    dest: &Path,
    log_path: &Path,
    data_dir: PathBuf,
    cfg: &mut serde_json::Value,
    tmp: &Path,
) -> Result<(), TunError> {
    use std::os::unix::fs::PermissionsExt;
    let work_dest = tmp.join("config.json");
    let from_staging = tmp.join("rule-sets");
    let ctx = ice_config_guard::GuardContext {
        data_dir: data_dir.clone(),
        resources_dir: data_dir,
        log_output: Some(log_path.to_path_buf()),
        cache_file_path: Some(dest.with_file_name("elevated-cache.db")),
        rule_set_staging_dir: Some(from_staging.clone()),
    };
    ice_config_guard::sanitize_for_elevated_core(cfg, &ctx)
        .map_err(|err| TunError::new(ErrorCode::TunConfigRejected, err.to_string()))?;
    let dest_staging =
        PathBuf::from(ice_tun_helper_proto::install_paths::CORE_RUN_DIR).join("rule-sets");
    if from_staging.is_dir() {
        remap_staged_rule_set_paths(cfg, &from_staging, &dest_staging)?;
    }
    let bytes = serde_json::to_vec(cfg).map_err(|err| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("encode sanitised config: {err}"),
        )
    })?;
    std::fs::write(&work_dest, bytes).map_err(|err| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("write temp sanitised config {}: {err}", work_dest.display()),
        )
    })?;
    std::fs::set_permissions(&work_dest, std::fs::Permissions::from_mode(0o600)).map_err(
        |err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("chmod temp sanitised config {}: {err}", work_dest.display()),
            )
        },
    )?;
    let run_dir = dest.parent().ok_or_else(|| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("sanitised config {} has no parent", dest.display()),
        )
    })?;
    let run_dir_s = run_dir.to_string_lossy().into_owned();
    let dest_s = dest.to_string_lossy().into_owned();
    let dest_staging_s = dest_staging.to_string_lossy().into_owned();
    let work_dest_s = work_dest.to_string_lossy().into_owned();
    sudo_n(
        &["mkdir", "-p", &run_dir_s, &dest_staging_s],
        "create root-owned run dir",
    )?;
    sudo_n(
        &["cp", &work_dest_s, &dest_s],
        "copy sanitised config into the root-owned run dir",
    )?;
    sudo_n(&["chmod", "600", &dest_s], "chmod sanitised config")?;
    sudo_n(&["chmod", "700", &run_dir_s], "chmod root-owned run dir")?;
    if from_staging.is_dir() {
        for entry in std::fs::read_dir(&from_staging).map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!(
                    "read temp rule_set staging {}: {err}",
                    from_staging.display()
                ),
            )
        })? {
            let entry = entry.map_err(|err| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!(
                        "read temp rule_set staging {}: {err}",
                        from_staging.display()
                    ),
                )
            })?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !is_staged_rule_set_name(name) {
                continue;
            }
            let from_s = entry.path().to_string_lossy().into_owned();
            let to = dest_staging.join(name);
            let to_s = to.to_string_lossy().into_owned();
            sudo_n(
                &["cp", &from_s, &to_s],
                "copy staged rule_set into the root-owned run dir",
            )?;
            sudo_n(&["chmod", "600", &to_s], "chmod staged rule_set")?;
        }
        sudo_n(
            &["chmod", "700", &dest_staging_s],
            "chmod rule_set staging dir",
        )?;
    }
    Ok(())
}

/// `<idx>.json` as the guard stages rule-sets now; `<idx>.srs` from older
/// guards is still copied so a leftover staging tree keeps working.
#[cfg(any(target_os = "macos", test))]
fn is_staged_rule_set_name(name: &str) -> bool {
    let Some(stem) = name
        .strip_suffix(".json")
        .or_else(|| name.strip_suffix(".srs"))
    else {
        return false;
    };
    !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(target_os = "macos")]
fn sudo_n(args: &[&str], context: &str) -> Result<(), TunError> {
    let status = Command::new("sudo")
        .arg("-n")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("{context} (sudo -n exit {status:?})"),
        )),
        Err(err) => Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("{context}: {err}"),
        )),
    }
}

/// Shared verify path for Child-based coordinators: callers implement
/// only the spawn seam; this fails if the process exits inside
/// [`STARTUP_CRASH_WINDOW`].
fn verify_then_start_child(
    spawn: impl FnOnce() -> Result<Child, TunError>,
    log_path: &Path,
) -> Result<Child, TunError> {
    let mut child = spawn()?;
    wait_for_child_liveness(&mut child, log_path)?;
    Ok(child)
}

fn wait_for_child_liveness(child: &mut Child, log_path: &Path) -> Result<(), TunError> {
    let deadline = Instant::now() + STARTUP_CRASH_WINDOW;
    loop {
        match child.try_wait() {
            Ok(Some(code)) => {
                return Err(TunError::new(
                    ErrorCode::TunHealthcheckFailed,
                    format!(
                        "elevated sing-box exited during startup (code {code}); check {}",
                        log_path.display()
                    ),
                ));
            }
            Ok(None) => {}
            Err(err) => {
                return Err(TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("poll elevated core: {err}"),
                ));
            }
        }
        if Instant::now() >= deadline {
            return Ok(());
        }
        std::thread::sleep(LIVENESS_POLL);
    }
}

/// Pid-file / scheduled-task handshake: the process is not a local `Child`.
/// Compiled on every host so unit tests can cover the wait; Windows TUN
/// start is the production caller.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn wait_for_pid_liveness(
    pid: u32,
    log_hint: &Path,
    is_alive: impl Fn(u32) -> bool,
) -> Result<(), TunError> {
    let deadline = Instant::now() + STARTUP_CRASH_WINDOW;
    loop {
        if !is_alive(pid) {
            return Err(TunError::new(
                ErrorCode::TunHealthcheckFailed,
                format!(
                    "elevated sing-box exited during startup (pid {pid}); check {}",
                    log_hint.display()
                ),
            ));
        }
        if Instant::now() >= deadline {
            return Ok(());
        }
        std::thread::sleep(LIVENESS_POLL);
    }
}

impl SudoCoreCoordinator {
    pub fn new(binary: PathBuf, log_path: PathBuf) -> Self {
        Self {
            binary,
            log_path,
            pid: None,
            launcher_pid: None,
            child: None,
        }
    }

    /// Read-only preflight: `sudo -n true`. Fails with
    /// `tun.permission_required` when the cached credential / NOPASSWD rule
    /// is missing, before any process or OS mutation.
    fn check_permission(&self) -> Result<(), TunError> {
        let status = Command::new("sudo")
            .args(["-n", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match status {
            Ok(status) if status.success() => Ok(()),
            Ok(_) => Err(TunError::new(
                ErrorCode::TunPermissionRequired,
                "dev sudo runner needs a cached root credential (`sudo -v`) or a NOPASSWD rule; use scripts/run-acceptance-macos-tun.sh, or authorize the helper",
            )),
            Err(err) => Err(TunError::new(
                ErrorCode::TunPermissionRequired,
                format!("sudo unavailable: {err}"),
            )),
        }
    }

    fn spawn_elevated(&self, config_path: &Path) -> Result<Child, TunError> {
        if !self.binary.is_file() {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!(
                    "sing-box binary not found at {} (dev sudo runner)",
                    self.binary.display()
                ),
            ));
        }
        if !config_path.is_file() {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("config not found at {}", config_path.display()),
            ));
        }
        if let Some(parent) = self.log_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("create log dir {}: {err}", parent.display()),
                )
            })?;
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
            .map_err(|err| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("open core log {}: {err}", self.log_path.display()),
                )
            })?;
        let log_err = log.try_clone().map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("clone core log handle: {err}"),
            )
        })?;
        Command::new("sudo")
            .arg("-n")
            .arg(&self.binary)
            .arg("run")
            .arg("-c")
            .arg(config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .spawn()
            .map_err(|err| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!(
                        "spawn sudo -n {} run -c {}: {err}",
                        self.binary.display(),
                        config_path.display()
                    ),
                )
            })
    }
}

impl CoreCoordinator for SudoCoreCoordinator {
    fn start_with_config(&mut self, config_path: &Path) -> Result<u32, TunError> {
        self.check_permission()?;
        if self.pid.is_some() || self.child.is_some() {
            self.stop()?;
        }
        let protected = elevated_config_dest(config_path);
        write_sanitized_elevated_config(
            config_path,
            &protected,
            &self.log_path,
            self.binary.parent(),
        )?;
        let child =
            match verify_then_start_child(|| self.spawn_elevated(&protected), &self.log_path) {
                Ok(child) => child,
                Err(err) => {
                    self.pid = None;
                    self.launcher_pid = None;
                    self.child = None;
                    return Err(err);
                }
            };
        let launcher_pid = child.id();
        self.launcher_pid = Some(launcher_pid);
        self.child = Some(child);

        // Depending on the host sudo policy, sudo may remain as a monitor
        // process while sing-box runs as its root-owned child. Track the
        // actual sing-box pid so TERM/KILL cannot leave that child behind.
        let pid = find_singbox_pid(launcher_pid, &self.binary, &protected).unwrap_or(launcher_pid);
        self.pid = Some(pid);
        tracing::info!(
            pid,
            launcher_pid,
            "elevated sing-box started via dev sudo runner"
        );
        Ok(pid)
    }

    fn stop(&mut self) -> Result<(), TunError> {
        let Some(pid) = self.pid else {
            return Ok(());
        };
        // A non-root shell cannot signal a root-owned process; terminate as
        // root. `sudo -n kill` fails harmlessly when the core already exited.
        let term = Command::new("sudo")
            .args(["-n", "kill", "-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match term {
            Ok(status) if status.success() || !pid_is_alive(pid) => {}
            Ok(_) => {
                return Err(TunError::new(
                    ErrorCode::TunRestoreFailed,
                    format!("sudo kill -TERM {pid} failed"),
                ));
            }
            Err(err) => {
                return Err(TunError::new(
                    ErrorCode::TunRestoreFailed,
                    format!("sudo kill -TERM {pid}: {err}"),
                ));
            }
        }
        #[cfg(unix)]
        self.signal_launcher(libc::SIGTERM, pid);

        let deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < deadline {
            if !pid_is_alive(pid) && self.reap_child_if_exited() {
                self.pid = None;
                self.launcher_pid = None;
                return Ok(());
            }
            std::thread::sleep(LIVENESS_POLL);
        }

        let _ = Command::new("sudo")
            .args(["-n", "kill", "-KILL", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        #[cfg(unix)]
        self.signal_launcher(libc::SIGKILL, pid);
        let deadline = Instant::now() + KILL_GRACE;
        while Instant::now() < deadline {
            if !pid_is_alive(pid) && self.reap_child_if_exited() {
                self.pid = None;
                self.launcher_pid = None;
                return Ok(());
            }
            std::thread::sleep(LIVENESS_POLL);
        }
        // A sudo monitor can outlive its command briefly. Once the root core
        // is gone, reap/terminate only that user-owned launcher process.
        if !pid_is_alive(pid) {
            if let Some(child) = self.child.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            self.child = None;
            self.pid = None;
            self.launcher_pid = None;
            return Ok(());
        }
        Err(TunError::new(
            ErrorCode::TunRecoveryRequired,
            format!("elevated sing-box (pid {pid}) survived TERM and KILL"),
        ))
    }
    fn set_dns(&mut self, service: &str, servers: &[String]) -> Result<(), TunError> {
        crate::helper_protocol::validate_set_dns(service, servers)?;
        #[cfg(target_os = "linux")]
        {
            if service == crate::linux::LINUX_RESOLV_CONF_SERVICE {
                return Err(TunError::new(
                    ErrorCode::TunNotSupported,
                    "static /etc/resolv.conf DNS management is not supported in dev-sudo mode; install the privileged ice-helper service instead",
                ));
            }
            self.check_permission()?;
            if servers.is_empty() {
                if !Path::new(&format!("/sys/class/net/{service}")).exists() {
                    let _ = run_sudo_resolvectl(&["flush-caches"]);
                    return Ok(());
                }
                run_sudo_resolvectl(&["revert", service])?;
                let _ = run_sudo_resolvectl(&["flush-caches"]);
                return Ok(());
            }
            let mut dns_args = vec!["dns", service];
            dns_args.extend(servers.iter().map(String::as_str));
            run_sudo_resolvectl(&dns_args)?;
            run_sudo_resolvectl(&["domain", service, "~."])?;
            let _ = run_sudo_resolvectl(&["default-route", service, "true"]);
            let _ = run_sudo_resolvectl(&["flush-caches"]);
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.check_permission()?;
            let mut args = vec!["-n", "networksetup", "-setdnsservers", service];
            if servers.is_empty() {
                // `networksetup` treats the literal "Empty" as "no DNS servers".
                args.push("Empty");
            } else {
                for server in servers {
                    args.push(server);
                }
            }
            let status = Command::new("sudo")
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            match status {
                Ok(status) if status.success() => Ok(()),
                Ok(_) => Err(TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("sudo networksetup -setdnsservers {service} failed (exit {status:?})"),
                )),
                Err(err) => Err(TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("run sudo networksetup -setdnsservers {service}: {err}"),
                )),
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn run_sudo_resolvectl(args: &[&str]) -> Result<(), TunError> {
    let output = Command::new("sudo")
        .arg("-n")
        .arg("resolvectl")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("run sudo -n resolvectl {args:?}: {err}"),
            )
        })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!(
                "sudo -n resolvectl {args:?} failed (exit {:?}): {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ))
    }
}

impl SudoCoreCoordinator {
    #[cfg(unix)]
    fn signal_launcher(&mut self, signal: i32, core_pid: u32) {
        let Some(launcher_pid) = self.launcher_pid else {
            return;
        };
        if launcher_pid == core_pid {
            return;
        }
        let launcher_alive = self
            .child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
        if launcher_alive {
            let signal_arg = format!("-{signal}");
            let _ = Command::new("sudo")
                .args(["-n", "kill", &signal_arg, &launcher_pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    fn reap_child_if_exited(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return self.pid.is_none_or(|pid| !pid_is_alive(pid));
        };
        match child.try_wait() {
            Ok(Some(_)) => {
                self.child = None;
                true
            }
            Ok(None) => false,
            Err(_) => !self.pid.is_some_and(pid_is_alive),
        }
    }
}

#[cfg(unix)]
fn find_singbox_pid(launcher_pid: u32, binary: &Path, config_path: &Path) -> Option<u32> {
    let output = Command::new("ps")
        .args(["-axo", "pid=,ppid=,command="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let binary = binary.to_string_lossy();
    let config = config_path.to_string_lossy();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse::<u32>().ok()?;
            let _ppid = fields.next()?.parse::<u32>().ok()?;
            let command = fields.collect::<Vec<_>>().join(" ");
            (pid != launcher_pid
                && command.contains(binary.as_ref())
                && command.contains(config.as_ref()))
            .then_some(pid)
        })
        .next()
}

#[cfg(not(unix))]
fn find_singbox_pid(_launcher_pid: u32, _binary: &Path, _config_path: &Path) -> Option<u32> {
    None
}

/// Unix liveness probe: `kill(pid, 0)` succeeds for our own processes and
/// returns EPERM for root-owned ones (alive); ESRCH means gone.
#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    // SAFETY: `kill(pid, 0)` only probes for existence; it touches no memory or handle.
    let rc = unsafe { libc::kill(pid as i32, 0) };
    rc == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Non-Unix fallback: the dev `sudo` runner cannot spawn a process on these
/// platforms, so a pid is never tracked and liveness is never consulted in
/// practice; report the process as gone (fail toward completion).
#[cfg(not(unix))]
fn pid_is_alive(_pid: u32) -> bool {
    false
}

/// Elevated runner for the Windows TUN path: the app process is not elevated,
/// so the core runs elevated.
///
#[cfg(target_os = "windows")]
struct KillOnCloseJob(#[allow(dead_code)] std::os::windows::io::OwnedHandle);

#[cfg(target_os = "windows")]
impl KillOnCloseJob {
    fn create_and_assign(child: &Child) -> Option<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        // SAFETY: anonymous job object with default security attributes.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return None;
        }
        // SAFETY: `job` is a newly created valid OS handle owned exclusively here.
        let owned = unsafe { OwnedHandle::from_raw_handle(job) };
        // SAFETY: plain C struct.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is valid and sized by `size_of`.
        let set_ok = unsafe {
            SetInformationJobObject(
                owned.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if set_ok == 0 {
            return None;
        }
        // SAFETY: `owned` and `child.as_raw_handle()` are valid handles.
        let assigned =
            unsafe { AssignProcessToJobObject(owned.as_raw_handle(), child.as_raw_handle() as _) };
        if assigned == 0 {
            return None;
        }
        Some(Self(owned))
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn ignore_ctrl_signal(ctrl_type: u32) -> i32 {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};
    i32::from(ctrl_type == CTRL_BREAK_EVENT || ctrl_type == CTRL_C_EVENT)
}

#[cfg(target_os = "windows")]
fn send_ctrl_break_to_group(pid: u32) -> bool {
    use windows_sys::Win32::System::Console::{
        AttachConsole, FreeConsole, GenerateConsoleCtrlEvent, GetConsoleWindow,
        SetConsoleCtrlHandler, CTRL_BREAK_EVENT,
    };

    // SAFETY: if we have no console, attach to the child's hidden console, ignore
    // CTRL_BREAK locally, deliver CTRL_BREAK_EVENT to `pid`'s process group, then
    // detach; if we already own a console, the child was spawned sharing it in its
    // own process group, so send CTRL_BREAK_EVENT directly while ignoring locally.
    unsafe {
        if GetConsoleWindow().is_null() {
            if AttachConsole(pid) == 0 {
                return false;
            }
            let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_signal), 1);
            let ok = GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) != 0;
            std::thread::sleep(Duration::from_millis(50));
            let _ = FreeConsole();
            let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_signal), 0);
            ok
        } else {
            let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_signal), 1);
            let ok = GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) != 0;
            std::thread::sleep(Duration::from_millis(50));
            let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_signal), 0);
            ok
        }
    }
}

/// The Windows TUN path requires an Administrator context: the wintun driver
/// is embedded in the bundled sing-box binary, and `WintunCreateAdapter`
/// needs admin. This runner requires the *current* process to already be
/// elevated (the live acceptance suite runs from an Administrator shell) and
/// spawns sing-box directly; the child inherits the elevation. `stop` is
/// graceful-first (`CTRL_BREAK_EVENT` to the child's process group, falling
/// back to `taskkill /T`, which the core uses to remove its WFP filters and
/// routes) with a forced `/F` fallback after `TERM_GRACE` — the strict-route
/// WFP filters must not be stranded, they black-hole host TCP (`docs/tun.md`).
#[cfg(target_os = "windows")]
pub struct WindowsElevatedCoreCoordinator {
    binary: PathBuf,
    log_path: PathBuf,
    child: Option<Child>,
    job: Option<KillOnCloseJob>,
}

#[cfg(target_os = "windows")]
impl WindowsElevatedCoreCoordinator {
    pub fn new(binary: PathBuf, log_path: PathBuf) -> Self {
        Self {
            binary,
            log_path,
            child: None,
            job: None,
        }
    }

    /// Read-only preflight: the current process must carry an elevated
    /// (Administrator) token. Fails with `tun.permission_required` before
    /// any process or OS mutation.
    fn check_elevation(&self) -> Result<(), TunError> {
        if process_is_elevated() {
            Ok(())
        } else {
            Err(TunError::new(
                ErrorCode::TunPermissionRequired,
                "TUN transitions need an elevated context (the core runs elevated to create the wintun adapter); run the acceptance suite from an Administrator shell",
            ))
        }
    }

    fn spawn_elevated(&self, config_path: &Path) -> Result<Child, TunError> {
        if !self.binary.is_file() {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!(
                    "sing-box binary not found at {} (dev elevated runner)",
                    self.binary.display()
                ),
            ));
        }
        if !config_path.is_file() {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("config not found at {}", config_path.display()),
            ));
        }
        if let Some(parent) = self.log_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("create log dir {}: {err}", parent.display()),
                )
            })?;
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
            .map_err(|err| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("open core log {}: {err}", self.log_path.display()),
                )
            })?;
        let log_err = log.try_clone().map_err(|err| {
            TunError::new(
                ErrorCode::TunApplyFailed,
                format!("clone core log handle: {err}"),
            )
        })?;
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Console::GetConsoleWindow;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        // SAFETY: `GetConsoleWindow` takes no arguments and returns null when detached.
        let has_console = unsafe { !GetConsoleWindow().is_null() };
        let creation_flags = if has_console {
            CREATE_NEW_PROCESS_GROUP
        } else {
            CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
        };
        Command::new(&self.binary)
            .arg("run")
            .arg("-c")
            .arg(config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .creation_flags(creation_flags)
            .spawn()
            .map_err(|err| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!(
                        "spawn {} run -c {}: {err}",
                        self.binary.display(),
                        config_path.display()
                    ),
                )
            })
    }
}

#[cfg(target_os = "windows")]
impl CoreCoordinator for WindowsElevatedCoreCoordinator {
    fn start_with_config(&mut self, config_path: &Path) -> Result<u32, TunError> {
        self.check_elevation()?;
        if self.child.is_some() {
            self.stop()?;
        }
        let protected = elevated_config_dest(config_path);
        write_sanitized_elevated_config(
            config_path,
            &protected,
            &self.log_path,
            self.binary.parent(),
        )?;
        let child =
            match verify_then_start_child(|| self.spawn_elevated(&protected), &self.log_path) {
                Ok(child) => child,
                Err(err) => {
                    self.child = None;
                    self.job = None;
                    return Err(err);
                }
            };
        let job = KillOnCloseJob::create_and_assign(&child);
        let pid = child.id();
        self.child = Some(child);
        self.job = job;
        tracing::info!(pid, "elevated sing-box started via the dev Windows runner");
        Ok(pid)
    }

    fn stop(&mut self) -> Result<(), TunError> {
        let Some(pid) = self.child.as_ref().map(|child| child.id()) else {
            self.job = None;
            return Ok(());
        };
        // Graceful first (`docs/tun.md`): only sing-box's shutdown path removes
        // its strict-route WFP filters, and a hard `/F` kill would strand them
        // and black-hole host TCP. Deliver `CTRL_BREAK_EVENT` to the process
        // group first, falling back to `taskkill /T` (WM_CLOSE), and force `/F`
        // only after `TERM_GRACE`.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let taskkill = ice_tun_pin::system32_tool("taskkill.exe");
        if !send_ctrl_break_to_group(pid) {
            let _ = Command::new(&taskkill)
                .args(["/PID", &pid.to_string(), "/T"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }

        // Bounded wait for the process tree to die on its own (graceful path).
        let deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < deadline {
            match self.child.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(Some(_)) => {
                        self.child = None;
                        self.job = None;
                        return Ok(());
                    }
                    Ok(None) => {}
                    Err(_) => {
                        self.child = None;
                        self.job = None;
                        return Ok(());
                    }
                },
                None => {
                    self.job = None;
                    return Ok(());
                }
            }
            std::thread::sleep(LIVENESS_POLL);
        }

        // Graceful close did not finish the tree; force-kill (WFP filters may
        // strand — the journal + recovery handle residue, and the next apply
        // recreates the filters).
        let kill = Command::new(&taskkill)
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        match kill {
            Ok(status) if status.success() => {}
            Ok(_) => {
                // taskkill fails harmlessly when the process already exited;
                // the handle decides.
                let still_alive = self
                    .child
                    .as_mut()
                    .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
                if still_alive {
                    return Err(TunError::new(
                        ErrorCode::TunRestoreFailed,
                        format!("taskkill /PID {pid} /T /F failed"),
                    ));
                }
            }
            Err(err) => {
                return Err(TunError::new(
                    ErrorCode::TunRestoreFailed,
                    format!("taskkill /PID {pid}: {err}"),
                ));
            }
        }
        // Bounded wait for the process tree to die after the forced kill.
        let deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < deadline {
            match self.child.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(Some(_)) => {
                        self.child = None;
                        self.job = None;
                        return Ok(());
                    }
                    Ok(None) => {}
                    Err(_) => {
                        self.child = None;
                        self.job = None;
                        return Ok(());
                    }
                },
                None => {
                    self.job = None;
                    return Ok(());
                }
            }
            std::thread::sleep(LIVENESS_POLL);
        }
        Err(TunError::new(
            ErrorCode::TunRecoveryRequired,
            format!("elevated sing-box (pid {pid}) survived taskkill /T /F"),
        ))
    }

    fn set_dns(&mut self, _service: &str, _servers: &[String]) -> Result<(), TunError> {
        Err(TunError::new(
            ErrorCode::TunApplyFailed,
            "system DNS mutation is not supported on the Windows dev runner",
        ))
    }
}

/// Whether the current process carries an elevated (Administrator) token.
#[cfg(target_os = "windows")]
pub fn process_is_elevated() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: the token handle is closed below, and `GetTokenInformation`
    // writes only into `elevation`, sized by `size_of`.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation: TOKEN_ELEVATION = std::mem::zeroed();
        let mut size = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut _ as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        );
        let _ = CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

/// Interactive user SID (`S-1-5-21-…`), including when the process token is
/// the UAC-filtered (medium IL) token of an Administrator.
#[cfg(target_os = "windows")]
pub fn current_user_sid_string() -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: `TOKEN_USER` and its SID live inside `buf`, and the returned
    // string is freed with `LocalFree`.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; words];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        );
        let _ = CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid_str = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid_str) == 0 || sid_str.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *sid_str.add(len) != 0 {
            len += 1;
        }
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(sid_str, len));
        let _ = LocalFree(sid_str as _);
        Some(value)
    }
}

/// Whether the interactive user is a member of Administrators, including the
/// UAC-filtered token where the group is `SE_GROUP_USE_FOR_DENY_ONLY`.
/// Standard users are false — over-the-shoulder UAC cannot make TUN work.
#[cfg(target_os = "windows")]
pub fn current_user_is_local_admin() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{
        CreateWellKnownSid, EqualSid, GetTokenInformation, TokenGroups,
        WinBuiltinAdministratorsSid, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_GROUPS,
        TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: `TOKEN_GROUPS` and its SID array live inside `buf`; the
    // well-known SID is sized by `SECURITY_MAX_SID_SIZE`.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenGroups, std::ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return false;
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; words];
        let ok = GetTokenInformation(
            token,
            TokenGroups,
            buf.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        );
        let _ = CloseHandle(token);
        if ok == 0 {
            return false;
        }
        let mut admin_sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut admin_len = SECURITY_MAX_SID_SIZE;
        if CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            std::ptr::null_mut(),
            admin_sid.as_mut_ptr() as *mut _,
            &mut admin_len,
        ) == 0
        {
            return false;
        }
        let groups = &*(buf.as_ptr() as *const TOKEN_GROUPS);
        let first = std::ptr::addr_of!(groups.Groups) as *const SID_AND_ATTRIBUTES;
        for i in 0..groups.GroupCount as usize {
            let saa = &*first.add(i);
            if EqualSid(saa.Sid, admin_sid.as_ptr() as *mut _) != 0 {
                return true;
            }
        }
        false
    }
}

/// Signal the elevated launcher to stop the core (per-user named event with
/// a DACL, with legacy global fallback for upgrades in progress).
#[cfg(target_os = "windows")]
pub fn signal_tun_stop_event() -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND};
    use windows_sys::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};

    fn wide_z(value: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        value.as_ref().encode_wide().chain(Some(0)).collect()
    }

    fn try_signal(event_name: &str) -> std::io::Result<()> {
        let name = wide_z(event_name);
        // SAFETY: `name` is NUL-terminated and outlives the call.
        let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `handle` came from `OpenEventW` and is non-null here.
        let ok = unsafe { SetEvent(handle) };
        let err = if ok == 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        // SAFETY: `handle` is closed exactly once, after capturing any error.
        unsafe {
            let _ = CloseHandle(handle);
        }
        match err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    if let Some(sid) = current_user_sid_string() {
        let scoped = ice_tun_pin::tun_stop_event_name_for_sid(&sid);
        match try_signal(&scoped) {
            Ok(()) => return Ok(()),
            Err(err) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => {}
            Err(err) => return Err(err),
        }
    }
    try_signal(ice_tun_pin::TUN_STOP_EVENT_NAME)
}

/// Fixed name of the scheduled task that runs the TUN core elevated (plan B:
/// scheduled-task elevation). The task is created once with the
/// highest-privilege flag (the creating moment is the only elevation the
/// user ever sees); afterwards `schtasks /Run` / `/End` start and stop the
/// elevated core without any UAC prompt.
pub const TUN_TASK_NAME: &str = ice_tun_pin::TUN_TASK_NAME;

/// Run `schtasks` with `CREATE_NO_WINDOW` (the calls come from the GUI app /
/// the status poll; without it every invocation flashes a console window).
#[cfg(target_os = "windows")]
fn run_schtasks(args: &[&str]) -> std::io::Result<std::process::ExitStatus> {
    use std::os::windows::process::CommandExt;
    Command::new(ice_tun_pin::system32_tool("schtasks.exe"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .status()
}

/// Whether the TUN scheduled task exists (exit-code probe; the zh-CN
/// `schtasks /Query` output is never parsed). Always `false` on non-Windows
/// hosts (no task concept there).
pub fn tun_task_exists() -> bool {
    #[cfg(target_os = "windows")]
    {
        let status = run_schtasks(&["/Query", "/TN", TUN_TASK_NAME]);
        matches!(status, Ok(status) if status.success())
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Whether the TUN task XML carries a parseable binary pin. Cheaper than
/// [`tun_task_pin_matches`] (no file hashes); used by the status poll so a
/// pin-less leftover task is not reported as ready. Always `false` on
/// non-Windows hosts.
pub fn tun_task_has_pin() -> bool {
    #[cfg(target_os = "windows")]
    {
        query_tun_task_xml()
            .as_deref()
            .and_then(ice_tun_pin::extract_tun_task_pin_from_xml)
            .is_some_and(|pin| pin.aux_sha256.is_some())
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Write the Unicode XML that [`tun_task_xml_create_args`] imports. `schtasks
/// /Create /XML` requires UTF-16 LE with a BOM.
pub fn write_tun_task_xml(
    xml_path: &Path,
    launcher: &Path,
    data_dir: &Path,
    pin: &str,
    user_sid: &str,
) -> std::io::Result<()> {
    let xml = ice_tun_pin::render_tun_task_xml(launcher, data_dir, pin, user_sid);
    std::fs::write(xml_path, ice_tun_pin::encode_utf16_le_bom(&xml))
}

/// The argv of the `schtasks /Create /XML` invocation that installs the TUN
/// task. Privilege, the on-demand action, and the SHA-256 pin live in the
/// XML — `schtasks /D` is a day-of-week flag and cannot store a description.
/// Must run from an elevated context exactly once; the runtime flow does
/// that through a single UAC prompt.
pub fn tun_task_xml_create_args(xml_path: &Path) -> Vec<String> {
    vec![
        "/Create".to_string(),
        "/TN".to_string(),
        TUN_TASK_NAME.to_string(),
        "/XML".to_string(),
        xml_path.display().to_string(),
        "/F".to_string(),
    ]
}

/// Quote argv for a Windows command line (ShellExecute `lpParameters` or
/// `cmd`) following `CommandLineToArgvW` backslash-doubling rules. Arguments
/// with spaces, tabs, quotes, or empty strings are wrapped.
pub fn quote_windows_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.is_empty() || arg.chars().any(|ch| ch == ' ' || ch == '\t' || ch == '"') {
                ice_tun_pin::quote_windows_arg_always(arg)
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Rebuild an argv list into a `cmd`-friendly `schtasks …` command line.
pub fn schtasks_command_line(args: &[String]) -> String {
    format!("schtasks {}", quote_windows_args(args))
}

/// Elevate `exe` with the `runas` verb and wait for it to exit.
///
/// `exe` must be a GUI-subsystem binary (this project's
/// `ice-tun-launcher.exe`). Elevating `cmd.exe` / `schtasks.exe` (console
/// subsystem) flashes a black window because ShellExecute cannot pass
/// `CREATE_NO_WINDOW`; the GUI launcher then runs `schtasks` with that flag.
/// Returns the child exit code. UAC cancel is `io::Error` with raw OS error
/// 1223 (`ERROR_CANCELLED`).
#[cfg(target_os = "windows")]
pub fn run_elevated_wait(exe: &Path, args: &[String]) -> std::io::Result<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    fn wide_z(value: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        value.as_ref().encode_wide().chain(Some(0)).collect()
    }

    let file = wide_z(exe);
    let verb = wide_z("runas");
    let params = quote_windows_args(args);
    let params_w = wide_z(&params);

    // SAFETY: `SHELLEXECUTEINFOW` is a plain C struct of integers and pointers;
    // all-zero is a valid value.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = if params.is_empty() {
        std::ptr::null()
    } else {
        params_w.as_ptr()
    };
    info.nShow = SW_HIDE;

    // ShellExecuteEx can load COM shell extensions; MSDN requires CoInitialize.
    // SAFETY: `CoInitializeEx` takes no pointers, and the matching
    // `CoUninitialize` runs in this scope.
    let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    let uninit = hr == 0 || hr == 1; // S_OK or S_FALSE
    let result = (|| {
        // SAFETY: `info` is fully initialised above and outlives the call; the
        // process handle it returns is waited on and closed here.
        let ok = unsafe { ShellExecuteExW(&mut info) };
        if ok == 0 {
            // SAFETY: `GetLastError` reads only thread-local state.
            let err = unsafe { GetLastError() };
            return Err(std::io::Error::from_raw_os_error(err as i32));
        }
        if info.hProcess.is_null() {
            return Err(std::io::Error::other(
                "elevated process handle was not returned",
            ));
        }
        // SAFETY: `info.hProcess` is live and no other wait is in flight.
        let wait = unsafe { WaitForSingleObject(info.hProcess, INFINITE) };
        if wait != WAIT_OBJECT_0 {
            // SAFETY: the process handle came from `ShellExecuteExW` and is
            // closed exactly once on this error path.
            unsafe {
                let _ = CloseHandle(info.hProcess);
            }
            return Err(std::io::Error::other(
                "waiting for the elevated process failed",
            ));
        }
        let mut code = 0u32;
        // SAFETY: `&mut code` is a valid `u32` and the handle is still open.
        let got = unsafe { GetExitCodeProcess(info.hProcess, &mut code) };
        let err = if got == 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        // SAFETY: the process handle is closed exactly once on the success path.
        unsafe {
            let _ = CloseHandle(info.hProcess);
        }
        if let Some(err) = err {
            return Err(err);
        }
        Ok(code)
    })();
    if uninit {
        // SAFETY: paired with the `CoInitializeEx` above, on the same thread and scope.
        unsafe { CoUninitialize() };
    }
    result
}

/// Whether the TUN scheduled task exists and its description pin, action
/// command, auxiliary runtime files, and optional `--data` directory match.
/// Always `false` on non-Windows hosts.
pub fn tun_task_pin_matches(launcher: &Path, data_dir: Option<&Path>) -> bool {
    #[cfg(target_os = "windows")]
    {
        verify_task_for_ensure(launcher, data_dir).is_ok()
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (launcher, data_dir);
        false
    }
}

/// Ensure hashes the per-user copies (detect app updates), the protected copies
/// (detect tampering), auxiliary DLLs/script, and the pinned `--data` dir.
/// Missing or mismatched state triggers re-elevation.
#[cfg(target_os = "windows")]
fn verify_task_for_ensure(user_launcher: &Path, data_dir: Option<&Path>) -> Result<(), TunError> {
    let (pin, protected, protected_core, xml) = load_verified_task_pin()?;
    if pin.aux_sha256.is_none() {
        return Err(TunError::new(
            ErrorCode::TunPermissionRequired,
            "TUN scheduled task pin is missing auxiliary runtime file hashes; re-run elevation setup",
        ));
    }
    pin_must_match(&pin, &protected, &protected_core, "protected")?;
    if let Some(data_dir) = data_dir {
        ice_tun_pin::task_config_path_matches(&xml, &data_dir.join("config.json"))
            .map_err(|msg| TunError::new(ErrorCode::TunApplyFailed, msg))?;
    }
    if ice_tun_pin::path_is_protected_launcher(user_launcher, &ice_tun_pin::program_files_dir()) {
        return Ok(());
    }
    let core = ice_tun_pin::core_beside_launcher(user_launcher).ok_or_else(|| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!(
                "TUN task launcher path {} has no parent",
                user_launcher.display()
            ),
        )
    })?;
    let protected_dir = protected.parent().ok_or_else(|| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!(
                "protected launcher path {} has no parent",
                protected.display()
            ),
        )
    })?;
    match ice_tun_pin::pin_matches_bundled_binaries(&pin, user_launcher, &core, protected_dir) {
        Ok(true) => Ok(()),
        Ok(false) => Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!(
                "bundled TUN launcher, core, or DLLs next to {} do not match the scheduled-task sha256 pin; refusing to start",
                core.display()
            ),
        )),
        Err(err) => Err(TunError::new(ErrorCode::TunApplyFailed, err)),
    }
}

#[cfg(target_os = "windows")]
fn load_verified_task_pin() -> Result<(ice_tun_pin::TunTaskPin, PathBuf, PathBuf, String), TunError>
{
    let xml = query_tun_task_xml().ok_or_else(|| {
        TunError::new(
            ErrorCode::TunPermissionRequired,
            format!("the TUN scheduled task {TUN_TASK_NAME} XML could not be read"),
        )
    })?;
    let pin = ice_tun_pin::extract_tun_task_pin_from_xml(&xml).ok_or_else(|| {
        TunError::new(
            ErrorCode::TunPermissionRequired,
            format!(
                "the TUN scheduled task {TUN_TASK_NAME} is missing the binary pin; run the one-time elevation setup (ensure_tun_elevation) before enabling capture"
            ),
        )
    })?;
    if pin.aux_sha256.is_none() {
        return Err(TunError::new(
            ErrorCode::TunPermissionRequired,
            "TUN scheduled task pin is missing auxiliary runtime file hashes; re-run elevation setup",
        ));
    }
    let program_files = ice_tun_pin::program_files_dir();
    let protected = ice_tun_pin::protected_launcher_path(&program_files);
    ice_tun_pin::verify_task_command(&xml, &protected)
        .map_err(|msg| TunError::new(ErrorCode::TunPermissionRequired, msg))?;
    let sid = current_user_sid_string().ok_or_else(|| {
        TunError::new(
            ErrorCode::TunPermissionRequired,
            "cannot resolve the interactive user SID",
        )
    })?;
    ice_tun_pin::verify_task_user_id(&xml, &sid)
        .map_err(|msg| TunError::new(ErrorCode::TunPermissionRequired, msg))?;
    let protected_core = ice_tun_pin::core_beside_launcher(&protected).ok_or_else(|| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!(
                "TUN protected launcher path {} has no parent",
                protected.display()
            ),
        )
    })?;
    Ok((pin, protected, protected_core, xml))
}

#[cfg(target_os = "windows")]
fn pin_must_match(
    pin: &ice_tun_pin::TunTaskPin,
    launcher: &Path,
    core: &Path,
    label: &str,
) -> Result<(), TunError> {
    match ice_tun_pin::pin_matches_files(pin, launcher, core) {
        Ok(true) => Ok(()),
        Ok(false) => Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!(
                "{label} TUN launcher or {} does not match the scheduled-task sha256 pin; refusing to start",
                core.display()
            ),
        )),
        Err(err) => Err(TunError::new(ErrorCode::TunApplyFailed, err)),
    }
}

#[cfg(target_os = "windows")]
fn query_tun_task_xml() -> Option<String> {
    use std::os::windows::process::CommandExt;
    let output = Command::new(ice_tun_pin::system32_tool("schtasks.exe"))
        .args(["/Query", "/TN", TUN_TASK_NAME, "/XML"])
        .stdin(Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(ice_tun_pin::decode_schtasks_output(&output.stdout))
}

/// Elevated runner for the Windows TUN path through the scheduled task
/// (plan B). The app process never needs to be elevated: the task (created
/// once) carries the highest-privilege token, and `schtasks /Run` / `/End`
/// trigger and terminate it without UAC. The task action is the protected
/// `ice-tun-launcher`, which spawns sing-box, writes its pid to the
/// handshake pid file, and honors a graceful-stop request via a named event.
#[cfg(target_os = "windows")]
pub struct TaskCoreCoordinator {
    launcher: PathBuf,
    pidfile: PathBuf,
    pid: Option<u32>,
}

#[cfg(target_os = "windows")]
impl TaskCoreCoordinator {
    pub fn new(launcher: PathBuf, pidfile: PathBuf) -> Self {
        Self {
            launcher,
            pidfile,
            pid: None,
        }
    }

    fn run_task(&self) -> Result<(), TunError> {
        let status = run_schtasks(&["/Run", "/TN", TUN_TASK_NAME]).map_err(|err| {
            TunError::new(ErrorCode::TunApplyFailed, format!("schtasks /Run: {err}"))
        })?;
        if status.success() {
            Ok(())
        } else {
            Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!(
                    "schtasks /Run failed (exit {}): the TUN task may be missing or disabled",
                    status.code().unwrap_or(-1)
                ),
            ))
        }
    }

    fn end_task(&self) {
        let _ = run_schtasks(&["/End", "/TN", TUN_TASK_NAME]);
    }

    fn reset_handshake(&mut self, protected_core: &Path) -> Result<(), TunError> {
        self.wait_until_previous_instance_gone(protected_core);
        if protected_launcher_is_running() {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                "previous TUN task instance is still running after schtasks /End; a new /Run would be ignored",
            ));
        }
        let _ = std::fs::remove_file(&self.pidfile);
        self.pid = None;
        Ok(())
    }

    fn wait_until_previous_instance_gone(&self, protected_core: &Path) {
        if let Some(pid) = self
            .pid
            .filter(|&pid| pid_matches_windows_image(pid, protected_core))
        {
            let deadline = Instant::now() + TERM_GRACE;
            while Instant::now() < deadline && pid_matches_windows_image(pid, protected_core) {
                std::thread::sleep(LIVENESS_POLL);
            }
        }
        if let Some(pid) = self.read_verified_pidfile(protected_core) {
            let deadline = Instant::now() + TERM_GRACE;
            while Instant::now() < deadline && pid_matches_windows_image(pid, protected_core) {
                std::thread::sleep(LIVENESS_POLL);
            }
        }
        let deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < deadline && protected_launcher_is_running() {
            std::thread::sleep(LIVENESS_POLL);
        }
    }

    fn previous_task_instance_running(&self, protected_core: &Path) -> bool {
        if self
            .pid
            .is_some_and(|pid| pid_matches_windows_image(pid, protected_core))
        {
            return true;
        }
        if self.read_verified_pidfile(protected_core).is_some() {
            return true;
        }
        protected_launcher_is_running()
    }

    fn read_verified_pidfile(&self, protected_core: &Path) -> Option<u32> {
        let contents = std::fs::read_to_string(&self.pidfile).ok()?;
        let pid = contents.trim().parse::<u32>().ok()?;
        (pid != 0 && pid_matches_windows_image(pid, protected_core)).then_some(pid)
    }

    fn wait_for_pidfile(
        &self,
        run_started: std::time::SystemTime,
        prev_error_mtime: Option<std::time::SystemTime>,
        protected_core: &Path,
    ) -> Result<u32, TunError> {
        let program_data = ice_tun_pin::program_data_dir();
        let run_error_path = ice_tun_pin::protected_run_error_path(&program_data);
        let freshness_floor = run_started
            .checked_sub(Duration::from_secs(2))
            .unwrap_or(std::time::UNIX_EPOCH);
        let deadline = Instant::now() + TASK_PIDFILE_WAIT;
        loop {
            if let Ok(meta) = std::fs::metadata(&run_error_path) {
                let fresh = meta
                    .modified()
                    .map(|m| m >= freshness_floor && prev_error_mtime.is_none_or(|prev| m > prev))
                    .unwrap_or(false);
                if fresh {
                    if let Some(detail) = ice_tun_pin::read_last_tun_install_error(&run_error_path)
                    {
                        return Err(TunError::new(
                            ErrorCode::TunApplyFailed,
                            format!("elevated TUN launcher failed before starting core: {detail}"),
                        ));
                    }
                }
            }
            if let Ok(meta) = std::fs::metadata(&self.pidfile) {
                let fresh = meta
                    .modified()
                    .map(|m| m >= freshness_floor)
                    .unwrap_or(false);
                if fresh {
                    if let Some(pid) = self.read_verified_pidfile(protected_core) {
                        return Ok(pid);
                    }
                }
            }
            if Instant::now() >= deadline {
                return Err(TunError::new(
                    ErrorCode::TunHealthcheckFailed,
                    format!(
                        "TUN task started but no live core pid appeared in {}",
                        self.pidfile.display()
                    ),
                ));
            }
            std::thread::sleep(LIVENESS_POLL);
        }
    }
}

/// Whether `pid` is live AND its executable image path matches `expected_image`.
#[cfg(target_os = "windows")]
fn pid_matches_windows_image(pid: u32, expected_image: &Path) -> bool {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: query-only process handle closed below.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let mut exit_code: u32 = 0;
    // SAFETY: `&mut exit_code` is valid and `handle` is live.
    let alive = unsafe { GetExitCodeProcess(handle, &mut exit_code) } != 0
        && exit_code == STILL_ACTIVE as u32;
    let matches = if alive {
        let mut buf = [0u16; 4096];
        let mut size = buf.len() as u32;
        // SAFETY: `buf` and `size` describe one writable buffer in this scope.
        if unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) } != 0
            && size > 0
        {
            let path = std::ffi::OsString::from_wide(&buf[..size as usize]);
            ice_tun_pin::command_matches_launcher(&path.to_string_lossy(), expected_image)
        } else {
            false
        }
    } else {
        false
    };
    // SAFETY: `handle` is closed exactly once.
    unsafe {
        let _ = CloseHandle(handle);
    }
    matches
}

/// Pure liveness probe for a pid from an unelevated process: the elevated
/// core is queryable via `PROCESS_QUERY_LIMITED_INFORMATION` across
/// integrity levels (`GetExitCodeProcess`), but not signalable.
#[cfg(target_os = "windows")]
fn pid_is_alive_windows(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: query-only access to a process id; a null handle is handled next.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(err) if err == ERROR_ACCESS_DENIED as i32 => true,
            Some(err) if err == ERROR_INVALID_PARAMETER as i32 => false,
            _ => false,
        };
    }
    let mut exit_code: u32 = 0;
    // SAFETY: `&mut exit_code` is valid and `handle` was opened above.
    let queried = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
    // SAFETY: `handle` is closed exactly once, after the last use.
    unsafe { CloseHandle(handle) };
    queried != 0 && exit_code == STILL_ACTIVE as u32
}

/// Whether a process whose image is the protected Program Files launcher is
/// still running. Used after `schtasks /End` (asynchronous) so `/Run` is not
/// silently ignored under `MultipleInstancesPolicy=IgnoreNew`.
#[cfg(target_os = "windows")]
fn protected_launcher_is_running() -> bool {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let expected = ice_tun_pin::protected_launcher_path(&ice_tun_pin::program_files_dir());
    let expected_name = expected
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ice-tun-launcher.exe");
    // SAFETY: no argument is a pointer; an invalid handle is rejected next.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
        return false;
    }
    // SAFETY: `PROCESSENTRY32W` is a plain struct of integers and arrays, and
    // `dwSize` is set before use.
    let mut entry = unsafe { std::mem::zeroed::<PROCESSENTRY32W>() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut running = false;
    let mut buf = [0u16; 4096];
    // SAFETY: `entry.dwSize` is set and the snapshot handle is live.
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more {
        let exe_len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let exe_name = String::from_utf16_lossy(&entry.szExeFile[..exe_len]);
        if exe_name.eq_ignore_ascii_case(expected_name) {
            let handle =
                // SAFETY: query-only access; a null handle skips the entry.
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID) };
            if !handle.is_null() {
                let mut size = buf.len() as u32;
                // SAFETY: `buf` and `size` describe one writable array owned by this scope.
                if unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) }
                    != 0
                    && size > 0
                {
                    let path = std::ffi::OsString::from_wide(&buf[..size as usize]);
                    if ice_tun_pin::command_matches_launcher(&path.to_string_lossy(), &expected) {
                        running = true;
                    }
                }
                // SAFETY: the per-process handle is closed exactly once here.
                unsafe {
                    let _ = CloseHandle(handle);
                }
            }
        }
        if running {
            break;
        }
        // SAFETY: `entry` stays sized by `dwSize` and the snapshot handle is live.
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    // SAFETY: the snapshot handle is closed exactly once after the loop.
    unsafe {
        let _ = CloseHandle(snapshot);
    }
    running
}

#[cfg(target_os = "windows")]
impl CoreCoordinator for TaskCoreCoordinator {
    // The task action (baked at creation) already carries the config path;
    // the runtime path is validated for equality so a moved data dir cannot
    // silently run a stale config.
    fn start_with_config(&mut self, config_path: &Path) -> Result<u32, TunError> {
        if !self.launcher.is_file() {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("TUN task launcher not found at {}", self.launcher.display()),
            ));
        }
        let (pin, protected, protected_core, xml) = load_verified_task_pin()?;
        pin_must_match(&pin, &protected, &protected_core, "protected")?;
        ice_tun_pin::task_config_path_matches(&xml, config_path)
            .map_err(|msg| TunError::new(ErrorCode::TunApplyFailed, msg))?;
        // `schtasks /End` is a full Task Scheduler round-trip. Skip it when
        // the previous instance is already gone (the usual toggle path).
        if self.previous_task_instance_running(&protected_core) {
            self.end_task();
            self.reset_handshake(&protected_core)?;
        } else {
            let _ = std::fs::remove_file(&self.pidfile);
            self.pid = None;
        }
        let run_error_path =
            ice_tun_pin::protected_run_error_path(&ice_tun_pin::program_data_dir());
        let prev_error_mtime = std::fs::metadata(&run_error_path)
            .ok()
            .and_then(|m| m.modified().ok());
        let run_started = std::time::SystemTime::now();
        self.run_task()?;
        let pid = match self.wait_for_pidfile(run_started, prev_error_mtime, &protected_core) {
            Ok(pid) => pid,
            Err(err) => {
                self.end_task();
                let _ = std::fs::remove_file(&self.pidfile);
                return Err(err);
            }
        };
        wait_for_pid_liveness(pid, &self.pidfile, pid_is_alive_windows)?;
        self.pid = Some(pid);
        tracing::info!(pid, "elevated sing-box started via the TUN scheduled task");
        Ok(pid)
    }

    fn stop(&mut self) -> Result<(), TunError> {
        use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;

        let protected_core =
            ice_tun_pin::protected_bin_dir(&ice_tun_pin::program_files_dir()).join("sing-box.exe");
        let target_pid = self
            .pid
            .filter(|&pid| pid_matches_windows_image(pid, &protected_core))
            .or_else(|| self.read_verified_pidfile(&protected_core));

        let is_still_running = |pid: Option<u32>| {
            pid.is_some_and(pid_is_alive_windows) || protected_launcher_is_running()
        };

        if !is_still_running(target_pid) {
            self.pid = None;
            return Ok(());
        }

        // Graceful-first (`docs/tun.md`): sing-box removes its strict-route WFP
        // filters on CTRL_BREAK_EVENT; a hard kill can strand them.
        let stop_wait = TERM_GRACE + KILL_GRACE;
        match signal_tun_stop_event() {
            Ok(()) => {
                let deadline = Instant::now() + stop_wait;
                while Instant::now() < deadline && is_still_running(target_pid) {
                    std::thread::sleep(LIVENESS_POLL);
                }
                if !is_still_running(target_pid) {
                    self.pid = None;
                    return Ok(());
                }
            }
            Err(err) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => {
                if !is_still_running(target_pid) {
                    self.pid = None;
                    return Ok(());
                }
                tracing::warn!(
                    "TUN stop event absent while elevated core/launcher still active; falling back to schtasks /End"
                );
            }
            Err(err) => {
                return Err(TunError::new(
                    ErrorCode::TunRestoreFailed,
                    format!("request TUN core stop: {err}"),
                ));
            }
        }

        self.end_task();
        let deadline = Instant::now() + stop_wait;
        while Instant::now() < deadline && is_still_running(target_pid) {
            std::thread::sleep(LIVENESS_POLL);
        }
        if is_still_running(target_pid) {
            return Err(TunError::new(
                ErrorCode::TunRecoveryRequired,
                format!(
                    "elevated TUN core (pid {:?}) or launcher survived the scheduled-task end",
                    target_pid
                ),
            ));
        }
        self.pid = None;
        Ok(())
    }

    fn set_dns(&mut self, _service: &str, _servers: &[String]) -> Result<(), TunError> {
        Err(TunError::new(
            ErrorCode::TunApplyFailed,
            "system DNS mutation is not supported on the Windows TUN task runner",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_coordinator_fails_cleanly_without_mutation() {
        let mut coordinator = DeferredCoreCoordinator;
        let err = coordinator
            .start_with_config(Path::new("/nonexistent/config.json"))
            .expect_err("deferred runner must fail");
        assert_eq!(err.code, ErrorCode::TunPermissionRequired);
        assert!(coordinator.stop().is_ok(), "stop is idempotent");
    }

    #[test]
    fn wait_for_child_liveness_reports_early_exit() {
        let mut child = if cfg!(windows) {
            Command::new("cmd")
                .args(["/C", "exit", "1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn exiting process")
        } else {
            Command::new("true")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn exiting process")
        };
        let err = wait_for_child_liveness(&mut child, Path::new("sing-box.log"))
            .expect_err("exited child must fail liveness");
        assert_eq!(err.code, ErrorCode::TunHealthcheckFailed);
    }

    #[test]
    fn wait_for_pid_liveness_reports_dead_pid() {
        let err = wait_for_pid_liveness(1, Path::new("pidfile"), |_| false)
            .expect_err("dead pid must fail liveness");
        assert_eq!(err.code, ErrorCode::TunHealthcheckFailed);
    }

    #[test]
    fn wait_for_pid_liveness_returns_before_the_old_two_second_window() {
        let started = Instant::now();
        wait_for_pid_liveness(1, Path::new("pidfile"), |_| true).expect("alive pid");
        assert!(
            started.elapsed() < Duration::from_millis(800),
            "success path must not sleep a multi-second liveness window, got {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn sudo_coordinator_stop_is_idempotent_before_start() {
        let mut coordinator = SudoCoreCoordinator::new(
            PathBuf::from("/nonexistent/sing-box"),
            PathBuf::from("/nonexistent/log"),
        );
        assert!(coordinator.stop().is_ok());
        assert_eq!(coordinator.pid, None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sudo_coordinator_set_dns_rejects_static_resolv_conf_on_linux() {
        let mut coordinator = SudoCoreCoordinator::new(
            PathBuf::from("/nonexistent/sing-box"),
            PathBuf::from("/nonexistent/log"),
        );
        let err = coordinator
            .set_dns(crate::linux::LINUX_RESOLV_CONF_SERVICE, &["9.9.9.9".into()])
            .expect_err("static resolv.conf is not supported in dev-sudo mode");
        assert_eq!(err.code, ErrorCode::TunNotSupported);

        let err = coordinator
            .set_dns("icebox0; rm -rf /", &["9.9.9.9".into()])
            .expect_err("invalid service name must fail validation");
        assert_eq!(err.code, ErrorCode::TunInvalidArgument);
    }

    #[test]
    fn windows_users_none_acl_grants_files_without_recursive_inherit_flags() {
        let reset = ice_tun_pin::icacls_reset_inheritance_args();
        let dir_grant =
            ice_tun_pin::icacls_grant_protected_args(true, ice_tun_pin::ProtectedUsersAccess::None);
        let file_grant = ice_tun_pin::icacls_grant_protected_args(
            false,
            ice_tun_pin::ProtectedUsersAccess::None,
        );
        for args in [&reset, &dir_grant, &file_grant] {
            assert!(
                args.iter()
                    .all(|a| !a.eq_ignore_ascii_case("/T") && !a.eq_ignore_ascii_case("/C")),
                "rule-set ACL icacls must not recurse with /T: {args:?}"
            );
        }
        assert!(
            file_grant.iter().any(|a| a == "*S-1-5-18:F"),
            "staged .srs files need SYSTEM:F, not (OI)(CI): {file_grant:?}"
        );
        assert!(
            dir_grant.iter().any(|a| a.contains("(OI)(CI)")),
            "the staging directory must stay inheritable for new copies: {dir_grant:?}"
        );
    }

    #[test]
    fn elevated_config_dest_uses_the_protected_run_dir_on_elevated_hosts() {
        let user = Path::new("/tmp/user-config.json");
        let dest = elevated_config_dest(user);
        #[cfg(windows)]
        {
            assert_eq!(
                dest,
                ice_tun_pin::protected_private_dir(&ice_tun_pin::program_data_dir())
                    .join("config.json")
            );
            assert!(
                !dest.ends_with(".elevated-config.json"),
                "Windows must not fall back to a user-dir sibling"
            );
        }
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                dest,
                PathBuf::from(ice_tun_helper_proto::install_paths::CORE_RUN_DIR)
                    .join("config.json")
            );
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            assert_eq!(dest, sibling_elevated_config(user));
        }
    }

    #[test]
    fn remap_staged_rule_set_paths_rewrites_into_the_protected_tree() {
        let dir = std::env::temp_dir().join(format!(
            "ice-box-remap-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let from = dir.join("tmp-rule-sets");
        std::fs::create_dir_all(&from).unwrap();
        let staged = from.join("0.json");
        std::fs::write(&staged, b"x").unwrap();
        let canon = staged.canonicalize().unwrap();
        let mut cfg = serde_json::json!({
            "route": { "rule_set": [{ "type": "local", "path": canon.to_string_lossy() }] }
        });
        let to =
            PathBuf::from("/Library/PrivilegedHelperTools/com.yilong-musk.icebox/run/rule-sets");
        remap_staged_rule_set_paths(&mut cfg, &from, &to).expect("remap");
        assert_eq!(
            cfg["route"]["rule_set"][0]["path"].as_str().unwrap(),
            to.join("0.json").to_string_lossy()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staged_rule_set_names_match_what_the_guard_writes() {
        for name in ["0.json", "12.json", "0.srs", "3.srs"] {
            assert!(is_staged_rule_set_name(name), "{name} must be copied");
        }
        for name in [
            ".json",
            ".srs",
            "a.json",
            "0.json.tmp",
            "0.txt",
            "config.json",
            "0",
        ] {
            assert!(!is_staged_rule_set_name(name), "{name} must be skipped");
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn write_sanitized_elevated_config_sets_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "ice-box-sanitize-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let user = dir.join("config.json");
        std::fs::write(
            &user,
            serde_json::to_vec(&ice_config_guard::minimal_allowed_config()).unwrap(),
        )
        .unwrap();
        let dest = sibling_elevated_config(&user);
        write_sanitized_elevated_config(&user, &dest, &dir.join("core.log"), None).expect("write");
        let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "sanitised config must be 0600");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn pid_liveness_probe_distinguishes_alive_and_gone() {
        assert!(pid_is_alive(0), "pid 0 (self/kernel) is alive");
        // A huge positive pid that no kernel can have assigned. NOTE: must
        // not be u32::MAX — as i32 that is -1, the "all processes" pid.
        assert!(
            !pid_is_alive(i32::MAX as u32 - 1),
            "an impossible pid must report gone (ESRCH)"
        );
    }

    #[test]
    fn tun_task_xml_create_args_import_the_unicode_task_file() {
        let xml_path =
            Path::new(r"C:\Users\admin\AppData\Roaming\com.yilong-musk.icebox\ice-box-tun.xml");
        let args = tun_task_xml_create_args(xml_path);
        assert_eq!(
            args,
            [
                "/Create",
                "/TN",
                TUN_TASK_NAME,
                "/XML",
                r"C:\Users\admin\AppData\Roaming\com.yilong-musk.icebox\ice-box-tun.xml",
                "/F",
            ]
        );
        assert_eq!(TUN_TASK_NAME, ice_tun_pin::TUN_TASK_NAME);
    }

    #[test]
    fn write_tun_task_xml_is_utf16_le_with_a_persisted_pin() {
        let dir = std::env::temp_dir().join(format!(
            "ice-box-tun-xml-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let xml_path = dir.join("ice-box-tun.xml");
        let launcher = Path::new(r"C:\Program Files\ice-box\ice-tun-launcher.exe");
        let pin = ice_tun_pin::format_tun_task_pin(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        );
        write_tun_task_xml(&xml_path, launcher, &dir, &pin, "S-1-5-21-1-2-3-1001").expect("write");
        let bytes = std::fs::read(&xml_path).expect("read");
        let xml = ice_tun_pin::decode_schtasks_output(&bytes);
        assert_eq!(
            ice_tun_pin::extract_tun_task_pin_from_xml(&xml)
                .expect("pin")
                .launcher_sha256,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        assert!(ice_tun_pin::command_matches_launcher(
            &ice_tun_pin::extract_tun_task_command_from_xml(&xml).expect("command"),
            launcher
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_xml_command_mismatch_is_rejected_even_when_pin_matches() {
        let launcher = Path::new(r"C:\Program Files\ice-box\ice-tun-launcher.exe");
        let data_dir = Path::new(r"C:\Users\admin\AppData\Roaming\com.yilong-musk.icebox");
        let pin = ice_tun_pin::format_tun_task_pin(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        );
        let xml = ice_tun_pin::render_tun_task_xml(launcher, data_dir, &pin, "S-1-5-21-1-2-3-1001");
        assert!(ice_tun_pin::extract_tun_task_pin_from_xml(&xml).is_some());
        ice_tun_pin::verify_task_command(&xml, launcher).expect("protected command");
        ice_tun_pin::verify_task_user_id(&xml, "S-1-5-21-1-2-3-1001").expect("user id");
        let err = ice_tun_pin::verify_task_command(
            &xml,
            Path::new(r"C:\Users\admin\ice-tun-launcher.exe"),
        )
        .expect_err("user-dir command");
        assert!(err.to_lowercase().contains("command"), "{err}");
        ice_tun_pin::task_config_path_matches(&xml, &data_dir.join("config.json"))
            .expect("matching data dir");
        let mismatch =
            ice_tun_pin::task_config_path_matches(&xml, Path::new(r"D:\elsewhere\config.json"))
                .expect_err("different data dir");
        assert!(mismatch.contains("different config path"), "{mismatch}");
    }

    #[test]
    fn quote_windows_args_quotes_spaces_but_not_apostrophes() {
        let args = [
            "--install".to_string(),
            "--user-sid".to_string(),
            r#"C:\Users\O'Brien\ice-box-tun.xml"#.to_string(),
        ];
        let line = quote_windows_args(&args);
        assert!(line.contains(r"C:\Users\O'Brien\ice-box-tun.xml"));
        assert!(
            !line.contains(r#""C:\Users\O'Brien\ice-box-tun.xml""#),
            "apostrophe-only paths do not need quotes"
        );

        let spaced = quote_windows_args(&[
            "--xml".to_string(),
            r"C:\Program Files\ice-box\ice-box-tun.xml".to_string(),
        ]);
        assert!(spaced.contains(r#""C:\Program Files\ice-box\ice-box-tun.xml""#));
    }

    #[test]
    fn schtasks_command_line_quotes_spaces_but_not_apostrophes() {
        let args = [
            "/Create".to_string(),
            "/XML".to_string(),
            r#"C:\Users\O'Brien\ice-box-tun.xml"#.to_string(),
        ];
        let command = schtasks_command_line(&args);
        assert!(command.contains(r"C:\Users\O'Brien\ice-box-tun.xml"));
        assert!(
            !command.contains(r#""C:\Users\O'Brien\ice-box-tun.xml""#),
            "apostrophe-only paths do not need cmd quotes"
        );

        let spaced = schtasks_command_line(&[
            "/XML".to_string(),
            r"C:\Program Files\ice-box\ice-box-tun.xml".to_string(),
        ]);
        assert!(spaced.contains(r#""C:\Program Files\ice-box\ice-box-tun.xml""#));
    }
}
