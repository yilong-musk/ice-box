// SPDX-License-Identifier: GPL-3.0-or-later

//! Linux elevation via Polkit (`pkexec`), with a `sudo` fallback when no
//! authentication agent is available.
//!
//! Prompts the user through the desktop's PolicyKit authentication agent and
//! executes the narrow `ice-helper` installer binary as root with direct argv
//! passing (never through a shell). Exit status 126 means the user dismissed
//! the dialog (`ElevateError::Cancelled`) and is final. Exit status 127 with
//! an explicit authorization or permission failure stays a denial. Exit 127
//! with no agent (or no `pkexec` at all) tries `sudo -n` first, then `sudo -A`
//! through zenity or kdialog.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{ElevateError, ElevateOutcome};

const PKEXEC_CANDIDATES: &[&str] = &["/usr/bin/pkexec", "/bin/pkexec", "/run/wrappers/bin/pkexec"];
const SUDO_CANDIDATES: &[&str] = &["/usr/bin/sudo", "/bin/sudo"];

/// Validate a `$PATH`-discovered `pkexec` binary: it must be a regular file
/// owned by root (`uid == 0`), have the setuid bit set (`0o4000`), and not be
/// group- or world-writable (`mode & 0o022 == 0`). This prevents a trojan
/// `pkexec` earlier in a user's `PATH` from harvesting the admin password.
pub(crate) fn is_trusted_pkexec_meta(is_file: bool, uid: u32, mode: u32) -> bool {
    is_file && uid == 0 && (mode & 0o4000 != 0) && (mode & 0o022 == 0)
}

fn is_trusted_pkexec(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|meta| is_trusted_pkexec_meta(meta.is_file(), meta.uid(), meta.mode()))
}

fn find_pkexec() -> Option<PathBuf> {
    for candidate in PKEXEC_CANDIDATES {
        let path = Path::new(candidate);
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("pkexec");
            if is_trusted_pkexec(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Run `tool` with `args` as root via `pkexec`, falling back to `sudo` when
/// polkit has no authentication agent.
pub fn run_as_admin(tool: &Path, args: &[&str]) -> Result<ElevateOutcome, ElevateError> {
    let Some(pkexec) = find_pkexec() else {
        return run_with_sudo(tool, args);
    };

    let output = Command::new(&pkexec)
        .arg(tool)
        .args(args)
        .output()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                ElevateError::Unsupported(format!(
                    "pkexec not found at {}: {err}",
                    pkexec.display()
                ))
            } else {
                ElevateError::LaunchFailed(format!("spawn {}: {err}", pkexec.display()))
            }
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if pkexec_exit_falls_back(output.status.code(), &stderr) {
        return run_with_sudo(tool, args);
    }
    map_pkexec_output(output.status.code(), &stdout, &stderr)
}

/// `pkexec` exit 127 is the no-agent case on machines without a polkit
/// dialog (tiling window managers). An explicit denial stays a denial.
pub fn pkexec_exit_falls_back(status_code: Option<i32>, stderr: &str) -> bool {
    if status_code != Some(127) {
        return false;
    }
    let lower = stderr.to_ascii_lowercase();
    let explicit_denial = lower.contains("not authorized")
        || lower.contains("permission denied")
        || lower.contains("access denied")
        || lower.contains("cannot access");
    !explicit_denial
}

fn find_sudo() -> Option<PathBuf> {
    for candidate in SUDO_CANDIDATES {
        let path = Path::new(candidate);
        if is_trusted_pkexec(path) {
            return Some(path.to_path_buf());
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("sudo");
            if is_trusted_pkexec(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn run_with_sudo(tool: &Path, args: &[&str]) -> Result<ElevateOutcome, ElevateError> {
    let sudo = find_sudo().ok_or_else(|| {
        ElevateError::Unsupported(
            "pkexec has no authentication agent and sudo is not available; run scripts/install-helper-linux.sh as root"
                .to_string(),
        )
    })?;
    match run_sudo(&sudo, true, None, tool, args) {
        Ok(outcome) => Ok(outcome),
        Err(SudoStep::NeedPassword) => {
            let askpass = GraphicalAskpass::create()?;
            match run_sudo(&sudo, false, Some(askpass.path()), tool, args) {
                Ok(outcome) => Ok(outcome),
                Err(SudoStep::NeedPassword) => Err(ElevateError::Denied(
                    "sudo did not accept the graphical password prompt".to_string(),
                )),
                Err(SudoStep::Failed(err)) => Err(err),
            }
        }
        Err(SudoStep::Failed(err)) => Err(err),
    }
}

enum SudoStep {
    NeedPassword,
    Failed(ElevateError),
}

fn run_sudo(
    sudo: &Path,
    noninteractive: bool,
    askpass: Option<&Path>,
    tool: &Path,
    args: &[&str],
) -> Result<ElevateOutcome, SudoStep> {
    let mut command = Command::new(sudo);
    if noninteractive {
        command.arg("-n");
    } else if let Some(askpass) = askpass {
        command.arg("-A").env("SUDO_ASKPASS", askpass);
    }
    let output = command
        .arg("--")
        .arg(tool)
        .args(args)
        .output()
        .map_err(|err| {
            SudoStep::Failed(ElevateError::LaunchFailed(format!("spawn sudo: {err}")))
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if noninteractive && sudo_needs_password(&stderr) {
        return Err(SudoStep::NeedPassword);
    }
    if !noninteractive && sudo_askpass_cancelled(&stderr) {
        return Err(SudoStep::Failed(ElevateError::Cancelled));
    }
    map_pkexec_output(output.status.code(), &stdout, &stderr).map_err(SudoStep::Failed)
}

fn sudo_askpass_cancelled(stderr: &str) -> bool {
    stderr
        .to_ascii_lowercase()
        .contains("no password was provided")
}

fn sudo_needs_password(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("password is required")
        || lower.contains("a terminal is required")
        || lower.contains("no tty")
}

struct GraphicalAskpass {
    path: PathBuf,
}

impl GraphicalAskpass {
    fn create() -> Result<Self, ElevateError> {
        if find_in_path("zenity").is_none() && find_in_path("kdialog").is_none() {
            return Err(ElevateError::Denied(
                "pkexec has no authentication agent, and neither zenity nor kdialog is available for a sudo password prompt; run scripts/install-helper-linux.sh as root"
                    .to_string(),
            ));
        }
        let path = std::env::temp_dir().join(format!(
            "ice-box-askpass-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        let script = "#!/bin/sh\n\
if command -v zenity >/dev/null 2>&1; then\n\
  exec zenity --password --title=ice-box\n\
fi\n\
if command -v kdialog >/dev/null 2>&1; then\n\
  exec kdialog --password 'ice-box needs administrator permission'\n\
fi\n\
exit 1\n";
        create_private_executable(&path, script)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for GraphicalAskpass {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn create_private_executable(path: &Path, contents: &str) -> Result<(), ElevateError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|err| {
            ElevateError::Io(format!("create sudo askpass {}: {err}", path.display()))
        })?;
    if let Err(err) = file.write_all(contents.as_bytes()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(ElevateError::Io(format!(
            "write sudo askpass {}: {err}",
            path.display()
        )));
    }
    // `File::set_permissions` is `fchmod` on the open descriptor, so a
    // replaced directory entry cannot redirect it and umask cannot clear
    // the execute bit.
    if let Err(err) = file.set_permissions(std::fs::Permissions::from_mode(0o700)) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(ElevateError::Io(format!(
            "fchmod sudo askpass {}: {err}",
            path.display()
        )));
    }
    Ok(())
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).find_map(|dir| {
        let candidate = dir.join(name);
        candidate.is_file().then_some(candidate)
    })
}

/// Map `pkexec` exit status + captured streams onto the shared `ElevateOutcome`
/// contract (`OK ...` / `ERROR: ...` on stdout).
pub fn map_pkexec_output(
    status_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> Result<ElevateOutcome, ElevateError> {
    let stderr_trimmed = stderr.trim();
    match status_code {
        // Polkit documented status 126: user dismissed the authentication dialog.
        Some(126) => Err(ElevateError::Cancelled),
        // Polkit documented status 127: not authorized / no agent / execution failed.
        Some(127) => {
            let detail = if stderr_trimmed.is_empty() {
                "polkit authorization failed (exit 127); ensure a polkit authentication agent is running and the helper binary is accessible to root".to_string()
            } else {
                let lower = stderr_trimmed.to_ascii_lowercase();
                if lower.contains("permission") || lower.contains("access") {
                    format!(
                        "{stderr_trimmed} (hint: root must be able to access and execute the helper binary; if running from an AppImage or private mount, ensure it is staged outside the mount or use scripts/install-helper-linux.sh)"
                    )
                } else {
                    stderr_trimmed.to_string()
                }
            };
            Err(ElevateError::Denied(detail))
        }
        Some(code) => {
            let merged = merge_streams(stdout, stderr);
            if code != 0 && merged.trim().is_empty() {
                return Err(ElevateError::LaunchFailed(format!(
                    "elevated tool exited with status {code} and produced no output"
                )));
            }
            Ok(ElevateOutcome { output: merged })
        }
        None => {
            let detail = if stderr_trimmed.is_empty() {
                "elevated tool terminated by signal".to_string()
            } else {
                format!("elevated tool terminated by signal: {stderr_trimmed}")
            };
            Err(ElevateError::LaunchFailed(detail))
        }
    }
}

fn merge_streams(stdout: &str, stderr: &str) -> String {
    match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (false, true) => stdout.to_string(),
        (true, false) => stderr.to_string(),
        (false, false) => {
            let mut merged = stdout.to_string();
            if !merged.ends_with('\n') {
                merged.push('\n');
            }
            merged.push_str(stderr);
            merged
        }
        (true, true) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_127_without_an_agent_falls_back_to_sudo() {
        assert!(pkexec_exit_falls_back(
            Some(127),
            "Error executing command as another user: No authentication agent found.\n"
        ));
        assert!(pkexec_exit_falls_back(Some(127), ""));
        assert!(!pkexec_exit_falls_back(Some(126), ""));
        assert!(!pkexec_exit_falls_back(Some(127), "Not authorized\n"));
        assert!(!pkexec_exit_falls_back(
            Some(127),
            "Error executing command as another user: Permission denied\n"
        ));
        assert!(!pkexec_exit_falls_back(Some(127), "Cannot access binary\n"));
    }

    #[test]
    fn sudo_password_prompt_is_detected_from_stderr() {
        assert!(sudo_needs_password("sudo: a password is required\n"));
        assert!(sudo_needs_password(
            "sudo: a terminal is required to read the password\n"
        ));
        assert!(!sudo_needs_password("ERROR: systemd is not running\n"));
        assert!(sudo_askpass_cancelled("sudo: no password was provided\n"));
        assert!(!sudo_askpass_cancelled("sudo: a password is required\n"));
    }

    #[test]
    fn askpass_executable_does_not_follow_a_symlink() {
        let dir = std::env::temp_dir().join(format!(
            "ice-box-askpass-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target");
        std::fs::write(&target, b"keep-me").unwrap();
        let link = dir.join("askpass");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(create_private_executable(&link, "#!/bin/sh\nexit 1\n").is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"keep-me");

        let path = dir.join("real");
        create_private_executable(&path, "#!/bin/sh\nexit 1\n").unwrap();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(meta.permissions().mode() & 0o777, 0o700);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exit_126_maps_to_cancelled() {
        let err = map_pkexec_output(
            Some(126),
            "",
            "Error executing command as another user: Request dismissed\n",
        )
        .unwrap_err();
        assert_eq!(err, ElevateError::Cancelled);
    }

    #[test]
    fn exit_127_maps_to_denied_with_stderr() {
        let err = map_pkexec_output(Some(127), "", "Not authorized\n").unwrap_err();
        assert!(matches!(err, ElevateError::Denied(msg) if msg.contains("Not authorized")));
    }

    #[test]
    fn exit_127_includes_hint_when_empty_or_permission_denied() {
        let empty = map_pkexec_output(Some(127), "", "").unwrap_err();
        assert!(matches!(
            empty,
            ElevateError::Denied(msg) if msg.contains("127") && msg.contains("accessible to root")
        ));

        let perm = map_pkexec_output(
            Some(127),
            "",
            "Error executing command as another user: Permission denied\n",
        )
        .unwrap_err();
        assert!(matches!(
            perm,
            ElevateError::Denied(msg)
                if msg.contains("Permission denied") && msg.contains("hint:")
        ));

        let access = map_pkexec_output(Some(127), "", "Cannot access binary\n").unwrap_err();
        assert!(matches!(
            access,
            ElevateError::Denied(msg)
                if msg.contains("Cannot access") && msg.contains("hint:")
        ));
    }

    #[test]
    fn pkexec_candidates_include_nixos_wrapper() {
        assert!(PKEXEC_CANDIDATES.contains(&"/run/wrappers/bin/pkexec"));
    }

    #[test]
    fn trusted_pkexec_meta_requires_root_setuid_non_writable_regular_file() {
        assert!(is_trusted_pkexec_meta(true, 0, 0o104755));
        assert!(is_trusted_pkexec_meta(true, 0, 0o4755));
        assert!(is_trusted_pkexec_meta(true, 0, 0o4711));

        // Not a regular file.
        assert!(!is_trusted_pkexec_meta(false, 0, 0o4755));
        // Not owned by root.
        assert!(!is_trusted_pkexec_meta(true, 1000, 0o4755));
        // Missing setuid bit.
        assert!(!is_trusted_pkexec_meta(true, 0, 0o0755));
        // Group-writable or world-writable.
        assert!(!is_trusted_pkexec_meta(true, 0, 0o4775));
        assert!(!is_trusted_pkexec_meta(true, 0, 0o4757));
        assert!(!is_trusted_pkexec_meta(true, 0, 0o4777));
    }

    #[test]
    fn ok_and_tool_error_lines_pass_through_to_outcome() {
        let ok = map_pkexec_output(Some(0), "OK helper installed\n", "").unwrap();
        assert_eq!(ok.output, "OK helper installed\n");

        let tool_err =
            map_pkexec_output(Some(1), "ERROR: systemd is not running\n", "extra\n").unwrap();
        assert!(tool_err
            .output
            .starts_with("ERROR: systemd is not running\n"));
        assert!(tool_err.output.contains("extra"));
    }

    #[test]
    fn silent_nonzero_and_signal_map_to_launch_failed() {
        let silent = map_pkexec_output(Some(1), "", "").unwrap_err();
        assert!(matches!(silent, ElevateError::LaunchFailed(_)));

        let signaled = map_pkexec_output(None, "", "killed").unwrap_err();
        assert!(matches!(signaled, ElevateError::LaunchFailed(_)));
    }
}
