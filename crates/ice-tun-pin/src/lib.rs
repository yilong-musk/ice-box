// SPDX-License-Identifier: GPL-3.0-or-later

//! Host-free helpers for the Windows TUN scheduled-task binary pin.
//!
//! Shared by `ice-tun-sys` and the `ice-tun-launcher` binary. The per-user
//! install directory is writable, so protected copies live under
//! `%ProgramFiles%\ice-box` and the scheduled task is created elevated from an
//! in-memory XML string, with the SHA-256 pin in
//! `RegistrationInfo/Description`. `schtasks /Run` and the launcher refuse to
//! start when the on-disk files do not match. Some Windows 11 builds reject an
//! unsigned `Exec/Command` (`0x80004005`), so the installer can register a
//! Microsoft-signed `wscript.exe` host instead; see `docs/tun.md` ("Windows").

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

/// Fixed name of the scheduled task that runs this launcher elevated.
pub const TUN_TASK_NAME: &str = "ice-box-tun";

/// Prefix of the scheduled-task description that carries the binary pin.
pub const TUN_TASK_PIN_PREFIX: &str = "ice-box-pin:";

/// Admin-owned VBScript that `wscript.exe` runs when Task Scheduler refuses
/// an unsigned `ice-tun-launcher.exe` as `Exec/Command`.
pub const TUN_RUN_SCRIPT_NAME: &str = "ice-tun-run.vbs";

/// Named event the unelevated app signals to request a graceful TUN stop.
/// Created by the elevated launcher in the Global namespace with a DACL that
/// grants the interactive user `EVENT_MODIFY_STATE` and a Medium integrity
/// label so a medium-IL client can set it.
pub const TUN_STOP_EVENT_NAME: &str = r"Global\ice-box-tun-stop";

/// Per-user named stop event (`Global\ice-box-tun-stop-<sid>`) so distinct
/// Windows accounts on the same host cannot squat or signal each other's core.
pub fn tun_stop_event_name_for_sid(sid: &str) -> String {
    format!("{TUN_STOP_EVENT_NAME}-{sid}")
}

/// SHA-256 pin of the launcher, sibling `sing-box.exe`, and optional auxiliary
/// runtime files (`wintun.dll`, `libcronet.dll`, `ice-tun-run.vbs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunTaskPin {
    pub launcher_sha256: String,
    pub core_sha256: String,
    pub aux_sha256: Option<String>,
}

/// argv modes of `ice-tun-launcher.exe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LauncherCommand {
    /// Run the elevated TUN core (`--data <app-data-dir>`).
    Run { data_dir: PathBuf },
    /// Copy binaries to `%ProgramFiles%\ice-box`, render the task XML in
    /// memory, and register it (`--install --data <dir> --user-sid <sid>`).
    Install { data_dir: PathBuf, user_sid: String },
    /// Delete the `ice-box-tun` scheduled task (`--delete-task`).
    DeleteTask,
}

/// Parse launcher argv (without argv0). Used by the binary and host-free tests.
pub fn parse_launcher_command(args: &[String]) -> Option<LauncherCommand> {
    let mut data_dir = None;
    let mut user_sid = None;
    let mut install = false;
    let mut delete = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--install" => install = true,
            "--delete-task" => delete = true,
            "--data" | "--data-dir" => {
                i += 1;
                data_dir = Some(PathBuf::from(args.get(i)?));
            }
            "--user-sid" => {
                i += 1;
                user_sid = Some(args.get(i)?.clone());
            }
            _ => return None,
        }
        i += 1;
    }
    match (install, delete, user_sid, data_dir) {
        (true, false, Some(user_sid), Some(data_dir))
            if !data_dir.as_os_str().is_empty() && is_windows_sid(&user_sid) =>
        {
            Some(LauncherCommand::Install { data_dir, user_sid })
        }
        (false, true, None, None) => Some(LauncherCommand::DeleteTask),
        (false, false, None, Some(data_dir)) if !data_dir.as_os_str().is_empty() => {
            Some(LauncherCommand::Run { data_dir })
        }
        _ => None,
    }
}

/// `S-1-5-…` security identifier (revision, authority, at least one sub-authority).
pub fn is_windows_sid(value: &str) -> bool {
    let rest = match value.strip_prefix("S-") {
        Some(rest) => rest,
        None => return false,
    };
    let mut n = 0usize;
    for part in rest.split('-') {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        n += 1;
    }
    n >= 3
}

/// Render the task description stored in `RegistrationInfo/Description`.
pub fn format_tun_task_pin(launcher_sha256: &str, core_sha256: &str) -> String {
    format!("{TUN_TASK_PIN_PREFIX}{launcher_sha256}:{core_sha256}")
}

/// Render the full task pin including the auxiliary runtime-files digest
/// (`wintun.dll`, `libcronet.dll`, `ice-tun-run.vbs`).
pub fn format_tun_task_pin_full(
    launcher_sha256: &str,
    core_sha256: &str,
    aux_sha256: &str,
) -> String {
    format!("{TUN_TASK_PIN_PREFIX}{launcher_sha256}:{core_sha256}:{aux_sha256}")
}

pub fn parse_tun_task_pin(description: &str) -> Option<TunTaskPin> {
    let rest = description.trim().strip_prefix(TUN_TASK_PIN_PREFIX)?;
    let mut parts = rest.split(':');
    let launcher = parts.next()?;
    let core = parts.next()?;
    let aux = parts.next();
    if parts.next().is_some() {
        return None;
    }
    if !is_sha256_hex(launcher) || !is_sha256_hex(core) {
        return None;
    }
    let aux_sha256 = match aux {
        Some(value) => {
            if !is_sha256_hex(value) {
                return None;
            }
            Some(value.to_ascii_lowercase())
        }
        None => None,
    };
    Some(TunTaskPin {
        launcher_sha256: launcher.to_ascii_lowercase(),
        core_sha256: core.to_ascii_lowercase(),
        aux_sha256,
    })
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

/// Read the pin out of `schtasks /Query /XML` output (`Description` or `Comment`).
pub fn extract_tun_task_pin_from_xml(xml: &str) -> Option<TunTaskPin> {
    for tag in ["Description", "Comment"] {
        if let Some(value) = xml_tag_value(xml, tag) {
            if let Some(pin) = parse_tun_task_pin(&value) {
                return Some(pin);
            }
        }
    }
    None
}

fn xml_tag_value(xml: &str, tag: &str) -> Option<String> {
    let close = format!("</{tag}>");
    let needle = format!("<{tag}");
    let mut start = 0;
    let content_start = loop {
        let rel = xml[start..].find(&needle)?;
        let after = start + rel + needle.len();
        let next = xml[after..].chars().next()?;
        if next == '>' {
            break after + 1;
        }
        if next.is_ascii_whitespace() {
            let gt = xml[after..].find('>')?;
            break after + gt + 1;
        }
        start = after;
    };
    let rest = xml.get(content_start..)?;
    let end = rest.find(&close)?;
    Some(xml_unescape(rest[..end].trim()))
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn xml_unescape(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Exec/Command from `schtasks /Query /XML` (the elevated launcher path).
pub fn extract_tun_task_command_from_xml(xml: &str) -> Option<String> {
    xml_tag_value(xml, "Command")
}

/// Exec/Arguments from `schtasks /Query /XML`.
pub fn extract_tun_task_args_from_xml(xml: &str) -> Option<String> {
    xml_tag_value(xml, "Arguments")
}

/// Principal/UserId from `schtasks /Query /XML`.
pub fn extract_tun_task_user_id_from_xml(xml: &str) -> Option<String> {
    xml_tag_value(xml, "UserId")
}

/// Parse `--data` / `--data-dir` from a scheduled-task Arguments string.
pub fn parse_data_dir_from_task_args(args: &str) -> Option<PathBuf> {
    let parts = split_windows_cmd_args(args);
    let mut i = 0;
    while i < parts.len() {
        if parts[i] == "--data" || parts[i] == "--data-dir" {
            let value = parts.get(i + 1)?.as_str();
            if value.is_empty() {
                return None;
            }
            return Some(PathBuf::from(value));
        }
        i += 1;
    }
    None
}

/// Reject characters that can confuse `WshShell.Run` (`%ENV%` expansion),
/// `CommandLineToArgvW` quote escaping, or XML/argument parsing.
pub fn validate_windows_data_dir(data_dir: &Path) -> Result<(), String> {
    let raw = data_dir
        .to_str()
        .ok_or_else(|| "Windows TUN data directory path is not valid UTF-8".to_string())?;
    if raw.is_empty() {
        return Err("Windows TUN data directory path is empty".to_string());
    }
    if raw
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '"' | '%'))
    {
        return Err(
            "Windows TUN data directory path contains disallowed characters ('\"', '%', or control characters)"
                .to_string(),
        );
    }
    Ok(())
}

/// Quote a single Windows command-line argument using `CommandLineToArgvW`
/// rules, always wrapping in `"..."` (matching Task Scheduler XML fixtures) and
/// doubling backslashes before `"` or the closing quote.
pub fn quote_windows_arg_always(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..backslashes * 2 + 1 {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..backslashes * 2 {
        out.push('\\');
    }
    out.push('"');
    out
}

fn split_windows_cmd_args(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut chars = args.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                let mut count = 1usize;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    count += 1;
                }
                if chars.peek() == Some(&'"') {
                    for _ in 0..count / 2 {
                        cur.push('\\');
                    }
                    if count % 2 == 1 {
                        chars.next();
                        cur.push('"');
                    }
                } else {
                    for _ in 0..count {
                        cur.push('\\');
                    }
                }
            }
            '"' => {
                if in_quote && chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quote = !in_quote;
                }
            }
            c if c.is_whitespace() && !in_quote => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Whether an Exec/Command value points at `launcher` (quotes and ASCII case
/// ignored so a Task Scheduler round-trip still matches).
pub fn command_matches_launcher(command: &str, launcher: &Path) -> bool {
    let trimmed = command.trim().trim_matches('"');
    Path::new(trimmed) == launcher || trimmed.eq_ignore_ascii_case(&launcher.display().to_string())
}

#[cfg(target_os = "windows")]
fn known_folder_path(folder_id: &windows_sys::core::GUID) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
    };
    use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;

    // SAFETY: `CoInitializeEx` initializes COM on the calling thread when not
    // already initialized; `S_OK` (0) and `S_FALSE` (1) must be balanced by
    // `CoUninitialize`, while `RPC_E_CHANGED_MODE` reuses the existing apartment.
    let com_hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    let should_uninit = com_hr == 0 || com_hr == 1;

    let mut raw: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: `folder_id` is a static Win32 GUID and `raw` receives a CoTaskMem-allocated
    // NUL-terminated UTF-16 string freed via `CoTaskMemFree` below.
    let hr = unsafe { SHGetKnownFolderPath(folder_id, 0, std::ptr::null_mut(), &mut raw) };
    let path = if hr < 0 || raw.is_null() {
        if !raw.is_null() {
            // SAFETY: `raw` was allocated by `SHGetKnownFolderPath`.
            unsafe { CoTaskMemFree(raw.cast()) };
        }
        None
    } else {
        // SAFETY: `raw` is a valid NUL-terminated UTF-16 buffer returned by Win32.
        let len = unsafe {
            let mut n = 0usize;
            while *raw.add(n) != 0 {
                n += 1;
            }
            n
        };
        // SAFETY: `raw` points to `len` valid UTF-16 code units.
        let path = PathBuf::from(std::ffi::OsString::from_wide(unsafe {
            std::slice::from_raw_parts(raw, len)
        }));
        // SAFETY: `raw` was allocated by `SHGetKnownFolderPath`.
        unsafe { CoTaskMemFree(raw.cast()) };
        (!path.as_os_str().is_empty()).then_some(path)
    };
    if should_uninit {
        // SAFETY: paired with the `CoInitializeEx` above on the same thread.
        unsafe { CoUninitialize() };
    }
    path
}

/// System `Program Files` directory. Uses `SHGetKnownFolderPath` on Windows so
/// an unprivileged process cannot spoof `%ProgramFiles%`.
pub fn program_files_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        known_folder_path(&windows_sys::Win32::UI::Shell::FOLDERID_ProgramFiles)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
    }
}

/// System `ProgramData` directory. Uses `SHGetKnownFolderPath` on Windows so
/// an unprivileged process cannot spoof `%ProgramData%`.
pub fn program_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        known_folder_path(&windows_sys::Win32::UI::Shell::FOLDERID_ProgramData)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
    }
}

/// Protected binaries (`ice-tun-launcher.exe`, `sing-box.exe`, DLLs).
pub fn protected_bin_dir(program_files: &Path) -> PathBuf {
    program_files.join("ice-box")
}

/// Admin-owned runtime tree (`run\sing-box.log`, `run\tun-task.pid`, `run\private`).
pub fn protected_data_dir(program_data: &Path) -> PathBuf {
    program_data.join("ice-box")
}

pub fn protected_run_dir(program_data: &Path) -> PathBuf {
    protected_data_dir(program_data).join("run")
}

/// Admin-only subdirectory (`UsersAccess::None`) under `run` holding sanitized
/// `config.json`, `cache.db`, and staged `rule-sets` so secrets are never
/// readable via `run`'s `Users:R` inheritance.
pub fn protected_private_dir(program_data: &Path) -> PathBuf {
    protected_run_dir(program_data).join("private")
}

/// Written by the elevated launcher when pre-spawn checks fail in `--data`
/// mode so the unelevated app fails fast with the real reason.
pub fn protected_run_error_path(program_data: &Path) -> PathBuf {
    protected_run_dir(program_data).join("last-run-error.txt")
}

/// Well-known SIDs used when locking ProgramData copies with `icacls`.
pub const SID_SYSTEM: &str = "*S-1-5-18";
/// `BUILTIN\Administrators`.
pub const SID_ADMINISTRATORS: &str = "*S-1-5-32-544";
/// `BUILTIN\Users`.
pub const SID_USERS: &str = "*S-1-5-32-545";

/// How `BUILTIN\Users` may access a protected ProgramData path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectedUsersAccess {
    None,
    Read,
    ReadExecute,
}

/// `icacls` extra args that disable inherited ACEs on **one** object.
///
/// Never include `/T`. `icacls /inheritance:r /T` followed by
/// `/grant SYSTEM:(OI)(CI)F Administrators:(OI)(CI)F /T` strips inherited
/// ACEs from files, then fails to restore `FILE_READ_DATA` because `(OI)(CI)`
/// is directory-only. Staged `rule-sets\*.srs` end up with an empty DACL, so
/// the second elevated TUN start dies with `Access is denied`.
pub fn icacls_reset_inheritance_args() -> Vec<String> {
    vec!["/inheritance:r".to_string()]
}

/// `icacls` extra args that grant SYSTEM + Administrators (and optional Users)
/// on **one** object. Directory grants use `(OI)(CI)` so *new* children inherit;
/// file grants must not, or the ACE does not apply to the file itself.
pub fn icacls_grant_protected_args(directory: bool, users: ProtectedUsersAccess) -> Vec<String> {
    let inherit = if directory { "(OI)(CI)" } else { "" };
    let mut extra = vec![
        "/grant:r".to_string(),
        format!("{SID_SYSTEM}:{inherit}F"),
        format!("{SID_ADMINISTRATORS}:{inherit}F"),
    ];
    match users {
        ProtectedUsersAccess::None => {}
        ProtectedUsersAccess::Read => extra.push(format!("{SID_USERS}:{inherit}R")),
        ProtectedUsersAccess::ReadExecute => extra.push(format!("{SID_USERS}:{inherit}RX")),
    }
    extra
}

pub fn protected_launcher_path(program_files: &Path) -> PathBuf {
    protected_bin_dir(program_files).join("ice-tun-launcher.exe")
}

/// Sibling of the protected launcher; executed by [`wscript_exe`].
pub fn protected_run_script_path(program_files: &Path) -> PathBuf {
    protected_bin_dir(program_files).join(TUN_RUN_SCRIPT_NAME)
}

/// System32 directory. Uses `GetSystemDirectoryW` on Windows so an
/// unprivileged caller cannot hijack `%SystemRoot%` / `%WINDIR%`.
pub fn windows_system32_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

        let mut buf = [0u16; 260];
        // SAFETY: `buf` is a writable UTF-16 buffer of `buf.len()` elements.
        let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if len > 0 && len < buf.len() {
            return PathBuf::from(std::ffi::OsString::from_wide(&buf[..len]));
        }
        if len >= buf.len() {
            let mut large = vec![0u16; len + 1];
            // SAFETY: `large` holds `len + 1` writable UTF-16 code units.
            let n = unsafe { GetSystemDirectoryW(large.as_mut_ptr(), large.len() as u32) } as usize;
            if n > 0 && n < large.len() {
                return PathBuf::from(std::ffi::OsString::from_wide(&large[..n]));
            }
        }
        PathBuf::from(r"C:\Windows\System32")
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("SystemRoot")
            .or_else(|| std::env::var_os("WINDIR"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("System32")
    }
}

/// Pinned path to a built-in Windows System32 utility (e.g. `schtasks.exe`,
/// `icacls.exe`, `takeown.exe`, `taskkill.exe`, `netsh.exe`, `route.exe`).
pub fn system32_tool(name: &str) -> PathBuf {
    windows_system32_dir().join(name)
}

/// GUI-subsystem Microsoft host; no console flash.
pub fn wscript_exe() -> PathBuf {
    windows_system32_dir().join("wscript.exe")
}

/// Not a permitted task host; kept so tests can build XML that verify rejects.
pub fn cmd_exe() -> PathBuf {
    windows_system32_dir().join("cmd.exe")
}

/// Not a permitted task host; kept so tests can build XML that verify rejects.
pub fn powershell_exe() -> PathBuf {
    windows_system32_dir()
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe")
}

/// VBScript that starts the protected launcher and waits (window style 0).
pub fn render_tun_run_vbs(launcher: &Path) -> String {
    let launcher_lit = vbs_string_literal(&launcher.display().to_string());
    format!(
        r#"Option Explicit
Dim launcher, dataDir, i, sh, cmd, trailingBs
launcher = {launcher_lit}
dataDir = ""
For i = 0 To WScript.Arguments.Count - 1
  If StrComp(WScript.Arguments(i), "--data", 1) = 0 Or StrComp(WScript.Arguments(i), "--data-dir", 1) = 0 Then
    If i + 1 <= WScript.Arguments.Count - 1 Then
      dataDir = WScript.Arguments(i + 1)
    End If
  End If
Next
If Len(dataDir) = 0 Or InStr(dataDir, "%") > 0 Or InStr(dataDir, Chr(34)) > 0 Then
  WScript.Quit 2
End If
Do While Len(dataDir) > 3 And Right(dataDir, 1) = "\"
  dataDir = Left(dataDir, Len(dataDir) - 1)
Loop
trailingBs = 0
Do While trailingBs < Len(dataDir) And Mid(dataDir, Len(dataDir) - trailingBs, 1) = "\"
  trailingBs = trailingBs + 1
Loop
If trailingBs > 0 Then
  dataDir = dataDir & String(trailingBs, "\")
End If
Set sh = CreateObject("WScript.Shell")
cmd = Chr(34) & launcher & Chr(34) & " --data " & Chr(34) & dataDir & Chr(34)
WScript.Quit sh.Run(cmd, 0, True)
"#
    )
}

fn vbs_string_literal(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

/// `wscript.exe //B "<script>" --data "<dir>"`.
pub fn wscript_task_arguments(script: &Path, data_dir: &Path) -> String {
    format!(
        "//B {} --data {}",
        quote_windows_arg_always(&script.display().to_string()),
        quote_windows_arg_always(&data_dir.display().to_string())
    )
}

/// Arguments for a PowerShell task host. Not registered; tests build XML
/// that [`verify_task_command`] must reject.
pub fn powershell_task_arguments(launcher: &Path, data_dir: &Path) -> String {
    let launch = launcher.display().to_string().replace('\'', "''");
    let data = data_dir.display().to_string().replace('\'', "''");
    format!(
        "-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -Command \"Start-Process -FilePath '{launch}' -ArgumentList '--data','{data}' -Wait -WindowStyle Hidden\" --data \"{}\"",
        data_dir.display()
    )
}

/// Arguments for a `cmd.exe` task host. Not registered; tests build XML
/// that [`verify_task_command`] must reject.
pub fn cmd_task_arguments(launcher: &Path, data_dir: &Path) -> String {
    format!(
        "/c start /b /wait \"\" \"{}\" --data \"{}\"",
        launcher.display(),
        data_dir.display()
    )
}

/// Sibling of a Windows-style path. `Path::parent` treats `\` as an ordinary
/// character on Unix, so unit tests (and Linux CI) would otherwise look for
/// a bare `ice-tun-run.vbs` token instead of the full Program Files path.
fn windows_path_sibling(path: &Path, name: &str) -> Option<PathBuf> {
    let raw = path.to_string_lossy().replace('/', "\\");
    let raw = raw.trim_end_matches('\\');
    let (parent, _) = raw.rsplit_once('\\')?;
    if parent.is_empty() {
        return None;
    }
    Some(PathBuf::from(format!("{parent}\\{name}")))
}

fn require_task_data_dir(args: &str) -> Result<(), String> {
    if parse_data_dir_from_task_args(args).is_none() {
        Err("scheduled-task Arguments are missing --data; re-run elevation setup".into())
    } else {
        Ok(())
    }
}

pub fn protected_core_log_path(program_data: &Path) -> PathBuf {
    protected_run_dir(program_data).join("sing-box.log")
}

pub fn protected_pidfile_path(program_data: &Path) -> PathBuf {
    protected_run_dir(program_data).join("tun-task.pid")
}

/// Pre-ProgramFiles copies (`%ProgramData%\ice-box\bin`). Left behind across
/// the path migration; the elevated installer deletes this tree after the
/// leftover `ice-box-tun` task has been removed.
pub fn legacy_protected_bin_dir(program_data: &Path) -> PathBuf {
    protected_data_dir(program_data).join("bin")
}

/// Written by the elevated installer on failure so the unelevated app can
/// surface a COM / `schtasks` detail (the GUI-subsystem launcher has no
/// console). Users-read; overwritten on the next install attempt.
pub fn protected_install_error_path(program_data: &Path) -> PathBuf {
    protected_run_dir(program_data).join("last-install-error.txt")
}

/// Read [`protected_install_error_path`]. `None` when missing or empty.
pub fn read_last_tun_install_error(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// `ITaskService::RegisterTask` takes a BSTR already in UTF-16. Declaring
/// `encoding="UTF-16"` in the prologue (correct for a BOM file handed to
/// `schtasks /Create /XML`) has been observed to fail XML validation on the
/// COM path. Strip the encoding so the parser treats the BSTR as native
/// Unicode.
pub fn task_xml_for_com_bstr(xml: &str) -> String {
    xml.replacen(" encoding=\"UTF-16\"", "", 1)
}

pub fn path_is_protected_launcher(exe: &Path, program_files: &Path) -> bool {
    command_matches_launcher(
        &exe.display().to_string(),
        &protected_launcher_path(program_files),
    )
}

fn count_xml_open_tags(xml: &str, tag: &str) -> usize {
    let needle = format!("<{tag}");
    let mut count = 0;
    let mut start = 0;
    while let Some(rel) = xml[start..].find(&needle) {
        let after = start + rel + needle.len();
        if let Some(next) = xml[after..].chars().next() {
            if next == '>' || next == '/' || next.is_ascii_whitespace() {
                count += 1;
            }
        }
        start = after;
    }
    count
}

/// `Command` must be the protected launcher, or a Microsoft-signed host
/// whose Arguments are exactly the installer template (Windows 11 Task
/// Scheduler rejects some unsigned Exec images with `0x80004005`).
pub fn verify_task_command(xml: &str, expected_launcher: &Path) -> Result<(), String> {
    if count_xml_open_tags(xml, "Exec") != 1
        || count_xml_open_tags(xml, "Command") != 1
        || count_xml_open_tags(xml, "ComHandler") != 0
        || count_xml_open_tags(xml, "SendEmail") != 0
        || count_xml_open_tags(xml, "ShowMessage") != 0
    {
        return Err(
            "scheduled-task XML must contain exactly one Exec/Command action; re-run elevation setup"
                .into(),
        );
    }
    let command = extract_tun_task_command_from_xml(xml)
        .ok_or_else(|| "scheduled-task XML is missing Exec/Command".to_string())?;
    let args = extract_tun_task_args_from_xml(xml).unwrap_or_default();
    if let Some(data_dir) = parse_data_dir_from_task_args(&args) {
        validate_windows_data_dir(&data_dir)?;
    }
    if command_matches_launcher(&command, expected_launcher) {
        return Ok(());
    }
    if command_matches_launcher(&command, &wscript_exe()) {
        let script = windows_path_sibling(expected_launcher, TUN_RUN_SCRIPT_NAME)
            .ok_or_else(|| "protected launcher path has no parent".to_string())?;
        verify_wscript_arguments(&args, &script)?;
        return require_task_data_dir(&args);
    }
    Err(
        "scheduled-task Command does not match the protected launcher; re-run elevation setup"
            .into(),
    )
}

/// `wscript //B <run-script> --data <dir>` and nothing else. A bait copy of
/// the protected script path after an attacker script must not pass.
fn verify_wscript_arguments(args: &str, expected_script: &Path) -> Result<(), String> {
    let parts = split_windows_cmd_args(args);
    let mut i = 0;
    while i < parts.len() {
        let p = parts[i].as_str();
        if p.eq_ignore_ascii_case("//B") || p.eq_ignore_ascii_case("//Nologo") {
            i += 1;
            continue;
        }
        break;
    }
    let rest = &parts[i..];
    if rest.len() != 3 {
        return Err(
            "scheduled-task wscript Arguments must be //B <protected run script> --data <dir>; re-run elevation setup"
                .into(),
        );
    }
    if !command_matches_launcher(&rest[0], expected_script) {
        return Err(
            "scheduled-task wscript Arguments do not reference the protected run script; re-run elevation setup"
                .into(),
        );
    }
    if rest[1] != "--data" && rest[1] != "--data-dir" {
        return Err(
            "scheduled-task wscript Arguments must pass --data after the run script; re-run elevation setup"
                .into(),
        );
    }
    if rest[2].is_empty() {
        return Err("scheduled-task Arguments are missing --data; re-run elevation setup".into());
    }
    Ok(())
}

/// `UserId` must be the interactive user's SID (the unelevated app, not an
/// over-the-shoulder administrator typed at UAC).
pub fn verify_task_user_id(xml: &str, expected_sid: &str) -> Result<(), String> {
    let user_id = extract_tun_task_user_id_from_xml(xml)
        .ok_or_else(|| "scheduled-task XML is missing Principal/UserId".to_string())?;
    if !user_id.eq_ignore_ascii_case(expected_sid) {
        return Err(
            "scheduled-task UserId does not match the interactive user; re-run elevation setup"
                .into(),
        );
    }
    Ok(())
}

/// Compare the task's `--data` directory with `config_path`'s parent.
/// Mismatch means the task would start a different config than the app wrote.
pub fn task_config_path_matches(xml: &str, config_path: &Path) -> Result<(), String> {
    let args = extract_tun_task_args_from_xml(xml)
        .ok_or_else(|| "scheduled-task XML is missing Exec/Arguments".to_string())?;
    let data_dir = parse_data_dir_from_task_args(&args)
        .ok_or_else(|| "scheduled-task Arguments are missing --data".to_string())?;
    let pinned = data_dir.join("config.json");
    if !paths_refer_to_same_file(&pinned, config_path) {
        return Err("task pinned to a different config path; re-run ensure_tun_elevation".into());
    }
    Ok(())
}

fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if let (Ok(left), Ok(right)) = (a.canonicalize(), b.canonicalize()) {
        return left == right;
    }
    let left = a.to_string_lossy().replace('/', "\\");
    let right = b.to_string_lossy().replace('/', "\\");
    left.eq_ignore_ascii_case(&right)
}

/// `Command` is the protected launcher; [`render_tun_task_xml_exec`] covers
/// signed-host wrappers.
pub fn render_tun_task_xml(launcher: &Path, data_dir: &Path, pin: &str, user_sid: &str) -> String {
    render_tun_task_xml_exec(
        launcher,
        &format!(
            "--data {}",
            quote_windows_arg_always(&data_dir.display().to_string())
        ),
        pin,
        user_sid,
    )
}

/// Task Scheduler 1.2 XML for `ice-box-tun`. `ITaskService::RegisterTask`
/// takes this string in memory — no on-disk XML. Privilege, the on-demand
/// action, and the SHA-256 pin live here. `schtasks /D` is a day of week,
/// not a description. The time trigger is in the past so the task never
/// auto-starts; `AllowStartOnDemand` keeps `schtasks /Run` working.
/// `ExecutionTimeLimit` is unlimited so a long-lived TUN core is not killed
/// at the 72-hour default. `UserId` is the interactive user's SID so an
/// over-the-shoulder UAC admin cannot silently own the task.
pub fn render_tun_task_xml_exec(
    command: &Path,
    arguments: &str,
    pin: &str,
    user_sid: &str,
) -> String {
    let command = xml_escape(&command.display().to_string());
    let arguments = xml_escape(arguments);
    let description = xml_escape(pin);
    let user_id = xml_escape(user_sid);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>{description}</Description>
    <URI>\{TUN_TASK_NAME}</URI>
  </RegistrationInfo>
  <Triggers>
    <TimeTrigger>
      <StartBoundary>1999-01-01T00:00:00</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user_id}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>{arguments}</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// UTF-16 LE with BOM. `schtasks /Create /XML` requires a Unicode file.
pub fn encode_utf16_le_bom(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

/// SHA-256 of a file, lowercase hex (pinned in the scheduled-task description).
/// Hashed in a streaming loop so a tens-of-MB `sing-box.exe` is never fully
/// buffered. Repeat calls for the same path/len/mtime reuse the digest so
/// TUN start/stop does not re-read the core on every toggle.
pub fn sha256_of_file(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).ok();
    let fingerprint = meta.as_ref().map(|meta| (meta.len(), meta.modified().ok()));
    if let Some((len, modified)) = fingerprint {
        if let Ok(cache) = sha256_cache().lock() {
            if let Some(hit) = cache.get(path) {
                if hit.len == len && hit.modified == modified {
                    return Ok(hit.digest.clone());
                }
            }
        }
    }
    let sha = sha256_of_file_uncached(path)?;
    if let Some((len, modified)) = fingerprint {
        if let Ok(mut cache) = sha256_cache().lock() {
            cache.insert(
                path.to_path_buf(),
                Sha256CacheEntry {
                    len,
                    modified,
                    digest: sha.clone(),
                },
            );
        }
    }
    Ok(sha)
}

fn sha256_of_file_uncached(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|err| format!("read {}: {err}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|err| format!("read {}: {err}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

struct Sha256CacheEntry {
    len: u64,
    modified: Option<SystemTime>,
    digest: String,
}

fn sha256_cache() -> &'static Mutex<HashMap<PathBuf, Sha256CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Sha256CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// SHA-256 of bytes, lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// Decode raw Windows console output (`netsh`, `route`, `schtasks` errors) using
/// UTF-8 first, then the active OEM code page on Windows, falling back to lossy UTF-8.
pub fn decode_windows_console_output(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    #[cfg(target_os = "windows")]
    if let Some(decoded) = decode_oem_bytes(bytes) {
        return decoded;
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Decode `bytes` using the system OEM code page (`GetOEMCP`).
#[cfg(target_os = "windows")]
pub fn decode_oem_bytes(bytes: &[u8]) -> Option<String> {
    use windows_sys::Win32::Globalization::{GetOEMCP, MultiByteToWideChar};
    if bytes.is_empty() {
        return Some(String::new());
    }
    let byte_len = i32::try_from(bytes.len()).ok()?;
    // SAFETY: `GetOEMCP` takes no arguments and cannot fail.
    let code_page = unsafe { GetOEMCP() };
    // SAFETY: `bytes` outlives the call and a null destination queries required length.
    let needed = unsafe {
        MultiByteToWideChar(
            code_page,
            0,
            bytes.as_ptr(),
            byte_len,
            std::ptr::null_mut(),
            0,
        )
    };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    // SAFETY: `wide` holds `needed` writable UTF-16 code units.
    let n = unsafe {
        MultiByteToWideChar(
            code_page,
            0,
            bytes.as_ptr(),
            byte_len,
            wide.as_mut_ptr(),
            needed,
        )
    };
    if n <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&wide[..n as usize]))
}

/// Decode `schtasks` stdout, which is often UTF-16 LE with a BOM or OEM-encoded on Windows.
pub fn decode_schtasks_output(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&chunk| u16::from_le_bytes(chunk))
            .collect();
        String::from_utf16_lossy(&units)
    } else if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&chunk| u16::from_be_bytes(chunk))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        decode_windows_console_output(bytes)
    }
}

/// The bundled sing-box next to `ice-tun-launcher.exe`.
pub fn core_beside_launcher(launcher: &Path) -> Option<PathBuf> {
    Some(launcher.parent()?.join("sing-box.exe"))
}

/// Auxiliary files pinned alongside `ice-tun-launcher.exe` and `sing-box.exe`
/// when present in the directory.
const PINNED_AUX_FILES: &[&str] = &[TUN_RUN_SCRIPT_NAME, "libcronet.dll", "wintun.dll"];

/// Deterministic SHA-256 summary over the auxiliary runtime files present in
/// `bin_dir` (`ice-tun-run.vbs`, `libcronet.dll`, `wintun.dll`). Passing
/// `include_run_script = false` excludes `ice-tun-run.vbs` (for comparing the
/// bundled app dir, which never contains the generated VBS wrapper).
pub fn compute_aux_pin(bin_dir: &Path, include_run_script: bool) -> Result<String, String> {
    let mut hasher = Sha256::new();
    for name in PINNED_AUX_FILES {
        if !include_run_script && *name == TUN_RUN_SCRIPT_NAME {
            continue;
        }
        let path = bin_dir.join(name);
        if path.is_file() {
            let digest = sha256_of_file(&path)?;
            hasher.update(name.as_bytes());
            hasher.update(b"=");
            hasher.update(digest.as_bytes());
            hasher.update(b"\n");
        }
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Whether both on-disk binaries (and optional auxiliary files when `pin.aux_sha256`
/// is present) match the scheduled-task pin.
pub fn pin_matches_files(pin: &TunTaskPin, launcher: &Path, core: &Path) -> Result<bool, String> {
    let launcher_sha = sha256_of_file(launcher)?;
    let core_sha = sha256_of_file(core)?;
    if launcher_sha != pin.launcher_sha256 || core_sha != pin.core_sha256 {
        return Ok(false);
    }
    if let Some(ref expected_aux) = pin.aux_sha256 {
        if let Some(dir) = launcher.parent() {
            let actual_aux = compute_aux_pin(dir, true)?;
            if &actual_aux != expected_aux {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Compare bundled binaries (which lack the generated `ice-tun-run.vbs`) against
/// the task pin: verifies launcher, core, and any sibling DLLs match the
/// protected copies.
pub fn pin_matches_bundled_binaries(
    pin: &TunTaskPin,
    launcher: &Path,
    core: &Path,
    protected_dir: &Path,
) -> Result<bool, String> {
    let launcher_sha = sha256_of_file(launcher)?;
    let core_sha = sha256_of_file(core)?;
    if launcher_sha != pin.launcher_sha256 || core_sha != pin.core_sha256 {
        return Ok(false);
    }
    if let Some(bundled_dir) = launcher.parent() {
        let bundled_dlls = compute_aux_pin(bundled_dir, false)?;
        let protected_dlls = compute_aux_pin(protected_dir, false)?;
        if bundled_dlls != protected_dlls {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAUNCHER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const CORE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const USER_SID: &str = "S-1-5-21-1-2-3-1001";

    #[test]
    fn pin_roundtrip_is_stable_and_rejects_junk() {
        let rendered = format_tun_task_pin(LAUNCHER, CORE);
        let parsed = parse_tun_task_pin(&rendered).expect("pin");
        assert_eq!(parsed.launcher_sha256, LAUNCHER);
        assert_eq!(parsed.core_sha256, CORE);
        assert!(parse_tun_task_pin("not-a-pin").is_none());
        assert!(parse_tun_task_pin(&format!("{TUN_TASK_PIN_PREFIX}short:hash")).is_none());
        assert!(parse_tun_task_pin(&format_tun_task_pin(LAUNCHER, "zzzz")).is_none());
        let mixed = format_tun_task_pin(&LAUNCHER.to_ascii_uppercase(), &CORE.to_ascii_uppercase());
        let parsed = parse_tun_task_pin(&mixed).expect("uppercase hex");
        assert_eq!(parsed.launcher_sha256, LAUNCHER);
        assert_eq!(parsed.core_sha256, CORE);
    }

    #[test]
    fn xml_extracts_description_or_comment() {
        let pin = format_tun_task_pin(LAUNCHER, CORE);
        let description = format!(
            "<Task><RegistrationInfo><Description>{pin}</Description></RegistrationInfo></Task>"
        );
        assert_eq!(
            extract_tun_task_pin_from_xml(&description).expect("description"),
            parse_tun_task_pin(&pin).expect("parsed")
        );
        let comment =
            format!("<Task><RegistrationInfo><Comment>{pin}</Comment></RegistrationInfo></Task>");
        assert_eq!(
            extract_tun_task_pin_from_xml(&comment).expect("comment"),
            parse_tun_task_pin(&pin).expect("parsed")
        );
        assert!(extract_tun_task_pin_from_xml("<Task/>").is_none());
        let attributed =
            format!("<Task><Description xml:space=\"preserve\">{pin}</Description></Task>");
        assert_eq!(
            extract_tun_task_pin_from_xml(&attributed).expect("attributed description"),
            parse_tun_task_pin(&pin).expect("parsed")
        );
    }

    #[test]
    fn render_tun_task_xml_stores_pin_highest_privilege_and_on_demand_action() {
        let pin = format_tun_task_pin(LAUNCHER, CORE);
        let launcher = Path::new(r"C:\Program Files\ice-box\ice-tun-launcher.exe");
        let data = Path::new(r"C:\Users\O'Brien\AppData\Roaming\com.yilong-musk.icebox");
        let xml = render_tun_task_xml(launcher, data, &pin, USER_SID);
        assert!(xml.contains(&format!("<Description>{pin}</Description>")));
        assert!(xml.contains(r"<URI>\ice-box-tun</URI>"));
        assert!(xml.contains(&format!("<UserId>{USER_SID}</UserId>")));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<AllowStartOnDemand>true</AllowStartOnDemand>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains(r"<Command>C:\Program Files\ice-box\ice-tun-launcher.exe</Command>"));
        assert!(xml.contains(
            r#"<Arguments>--data &quot;C:\Users\O&apos;Brien\AppData\Roaming\com.yilong-musk.icebox&quot;</Arguments>"#
        ));
        assert_eq!(
            extract_tun_task_pin_from_xml(&xml).expect("pin from rendered xml"),
            parse_tun_task_pin(&pin).expect("parsed")
        );
        assert!(command_matches_launcher(
            &extract_tun_task_command_from_xml(&xml).expect("command"),
            launcher
        ));
        assert!(!command_matches_launcher(
            r"C:\other\ice-tun-launcher.exe",
            launcher
        ));
    }

    #[test]
    fn render_tun_task_xml_escapes_ampersand_paths() {
        let pin = format_tun_task_pin(LAUNCHER, CORE);
        let xml = render_tun_task_xml(
            Path::new(r"C:\a&b\ice-tun-launcher.exe"),
            Path::new(r"C:\data"),
            &pin,
            USER_SID,
        );
        assert!(xml.contains(r"<Command>C:\a&amp;b\ice-tun-launcher.exe</Command>"));
        assert!(command_matches_launcher(
            &extract_tun_task_command_from_xml(&xml).expect("command"),
            Path::new(r"C:\a&b\ice-tun-launcher.exe"),
        ));
    }

    #[test]
    fn encode_utf16_le_bom_round_trips_through_schtasks_decoder() {
        let xml = render_tun_task_xml(
            Path::new(r"C:\ice-box\ice-tun-launcher.exe"),
            Path::new(r"C:\data"),
            &format_tun_task_pin(LAUNCHER, CORE),
            USER_SID,
        );
        let encoded = encode_utf16_le_bom(&xml);
        assert_eq!(&encoded[..2], [0xFF, 0xFE]);
        assert_eq!(decode_schtasks_output(&encoded), xml);
    }

    #[test]
    fn sha256_of_hello_is_stable() {
        let dir = std::env::temp_dir().join(format!(
            "ice-box-tun-pin-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hello");
        std::fs::write(&file, b"hello").unwrap();
        assert_eq!(
            sha256_of_file(&file).expect("sum"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(
            sha256_of_file(&file).expect("cached"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        std::fs::write(&file, b"hello!").unwrap();
        assert_eq!(
            sha256_of_file(&file).expect("rewritten"),
            sha256_hex(b"hello!")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pin_matches_files_detects_replacement() {
        let dir = std::env::temp_dir().join(format!(
            "ice-box-tun-pin-files-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let launcher = dir.join("ice-tun-launcher.exe");
        let core = dir.join("sing-box.exe");
        std::fs::write(&launcher, b"launcher-v1").unwrap();
        std::fs::write(&core, b"core-v1").unwrap();
        let pin = TunTaskPin {
            launcher_sha256: sha256_of_file(&launcher).unwrap(),
            core_sha256: sha256_of_file(&core).unwrap(),
            aux_sha256: None,
        };
        assert!(pin_matches_files(&pin, &launcher, &core).expect("match"));
        std::fs::write(&core, b"core-replaced").unwrap();
        assert!(!pin_matches_files(&pin, &launcher, &core).expect("mismatch"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decode_schtasks_output_handles_utf16le_bom() {
        let text = "hello";
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_schtasks_output(&bytes), "hello");
        assert_eq!(decode_schtasks_output(b"ascii"), "ascii");
    }

    #[test]
    fn core_beside_launcher_joins_sing_box_exe() {
        let launcher = PathBuf::from("opt")
            .join("ice-box")
            .join("ice-tun-launcher.exe");
        let path = core_beside_launcher(&launcher).expect("parent");
        assert_eq!(path.file_name().unwrap(), "sing-box.exe");
        assert_eq!(path.parent(), launcher.parent());
    }

    #[test]
    fn parse_launcher_command_accepts_run_install_and_delete() {
        assert_eq!(
            parse_launcher_command(&["--data".into(), r"C:\data".into()]),
            Some(LauncherCommand::Run {
                data_dir: PathBuf::from(r"C:\data"),
            })
        );
        assert_eq!(
            parse_launcher_command(&["--delete-task".into()]),
            Some(LauncherCommand::DeleteTask)
        );
        assert_eq!(
            parse_launcher_command(&[
                "--install".into(),
                "--data".into(),
                r"C:\data".into(),
                "--user-sid".into(),
                USER_SID.into(),
            ]),
            Some(LauncherCommand::Install {
                data_dir: PathBuf::from(r"C:\data"),
                user_sid: USER_SID.to_string(),
            })
        );
        assert_eq!(
            parse_launcher_command(&[
                "--install".into(),
                "--data-dir".into(),
                r"C:\data".into(),
                "--user-sid".into(),
                USER_SID.into(),
            ]),
            Some(LauncherCommand::Install {
                data_dir: PathBuf::from(r"C:\data"),
                user_sid: USER_SID.to_string(),
            })
        );
        assert!(
            parse_launcher_command(&["--install".into(), "--data".into(), r"C:\data".into()])
                .is_none()
        );
        assert!(parse_launcher_command(&[
            "--install".into(),
            "--data".into(),
            r"C:\data".into(),
            "--user-sid".into(),
            "not-a-sid".into(),
        ])
        .is_none());
        assert!(parse_launcher_command(&["--install-task".into()]).is_none());
        assert!(parse_launcher_command(&[
            "--data".into(),
            r"C:\data".into(),
            "--delete-task".into()
        ])
        .is_none());
        assert!(parse_launcher_command(&["--unknown".into()]).is_none());
    }

    #[test]
    fn is_windows_sid_accepts_user_and_well_known() {
        assert!(is_windows_sid(USER_SID));
        assert!(is_windows_sid("S-1-5-18"));
        assert!(is_windows_sid("S-1-5-32-544"));
        assert!(!is_windows_sid(""));
        assert!(!is_windows_sid("S-1-5"));
        assert!(!is_windows_sid("S-1-5-21-abc"));
        assert!(!is_windows_sid("not-a-sid"));
    }

    #[test]
    fn extract_args_and_verify_command_from_rendered_xml() {
        let launcher = Path::new(r"C:\Program Files\ice-box\ice-tun-launcher.exe");
        let data_dir = Path::new(r"C:\Users\admin\AppData\Roaming\com.yilong-musk.icebox");
        let xml = render_tun_task_xml(launcher, data_dir, "ice-box-pin:aa:bb", USER_SID);
        assert!(verify_task_command(&xml, launcher).is_ok());
        verify_task_user_id(&xml, USER_SID).expect("user id");
        let other = Path::new(r"C:\Users\admin\ice-tun-launcher.exe");
        let err = verify_task_command(&xml, other).expect_err("command mismatch");
        assert!(err.contains("Command"), "{err}");
        let sid_err = verify_task_user_id(&xml, "S-1-5-21-9-9-9-9").expect_err("sid mismatch");
        assert!(sid_err.contains("UserId"), "{sid_err}");
        assert_eq!(
            parse_data_dir_from_task_args(&extract_tun_task_args_from_xml(&xml).unwrap())
                .as_deref(),
            Some(data_dir)
        );
        task_config_path_matches(&xml, &data_dir.join("config.json")).expect("match");
        let mismatch = task_config_path_matches(&xml, Path::new(r"D:\other\config.json"))
            .expect_err("mismatch");
        assert!(mismatch.contains("different config path"), "{mismatch}");
    }

    #[test]
    fn protected_launcher_path_joins_programfiles() {
        let pf = Path::new("/programfiles");
        assert_eq!(
            protected_launcher_path(pf),
            PathBuf::from("/programfiles/ice-box/ice-tun-launcher.exe")
        );
        assert!(path_is_protected_launcher(&protected_launcher_path(pf), pf));
        let pd = Path::new("/programdata");
        assert_eq!(
            protected_core_log_path(pd),
            PathBuf::from("/programdata/ice-box/run/sing-box.log")
        );
        assert_eq!(
            protected_pidfile_path(pd),
            PathBuf::from("/programdata/ice-box/run/tun-task.pid")
        );
        assert_eq!(
            legacy_protected_bin_dir(pd),
            PathBuf::from("/programdata/ice-box/bin")
        );
        assert_eq!(
            protected_install_error_path(pd),
            PathBuf::from("/programdata/ice-box/run/last-install-error.txt")
        );
        assert_eq!(
            protected_run_script_path(pf),
            PathBuf::from("/programfiles/ice-box/ice-tun-run.vbs")
        );
    }

    #[test]
    fn verify_task_command_accepts_signed_host_wrappers() {
        let launcher = Path::new(r"C:\Program Files\ice-box\ice-tun-launcher.exe");
        let data_dir = Path::new(r"C:\Users\admin\AppData\Roaming\com.yilong-musk.icebox");
        let pin = "ice-box-pin:aa:bb";
        let script = Path::new(r"C:\Program Files\ice-box\ice-tun-run.vbs");

        let wscript_xml = render_tun_task_xml_exec(
            &wscript_exe(),
            &wscript_task_arguments(script, data_dir),
            pin,
            USER_SID,
        );
        verify_task_command(&wscript_xml, launcher).expect("wscript wrapper");
        task_config_path_matches(&wscript_xml, &data_dir.join("config.json"))
            .expect("wscript data");

        let wrong_script = render_tun_task_xml_exec(
            &wscript_exe(),
            &wscript_task_arguments(Path::new(r"C:\Temp\evil.vbs"), data_dir),
            pin,
            USER_SID,
        );
        let err = verify_task_command(&wrong_script, launcher).expect_err("wrong vbs");
        assert!(err.contains("run script"), "{err}");

        // A decoy script whose Arguments merely *contain* the protected vbs
        // path must not pass (the old delimiter-token check accepted this).
        let decoy = render_tun_task_xml_exec(
            &wscript_exe(),
            &format!(
                "//B \"C:\\Temp\\evil.vbs\" \"{}\" --data \"{}\"",
                script.display(),
                data_dir.display()
            ),
            pin,
            USER_SID,
        );
        let err = verify_task_command(&decoy, launcher).expect_err("decoy path token");
        assert!(err.contains("wscript Arguments"), "{err}");

        let ps_xml = render_tun_task_xml_exec(
            &powershell_exe(),
            &powershell_task_arguments(launcher, data_dir),
            pin,
            USER_SID,
        );
        let err = verify_task_command(&ps_xml, launcher).expect_err("powershell rejected");
        assert!(err.contains("Command"), "{err}");

        let cmd_xml = render_tun_task_xml_exec(
            &cmd_exe(),
            &cmd_task_arguments(launcher, data_dir),
            pin,
            USER_SID,
        );
        let err = verify_task_command(&cmd_xml, launcher).expect_err("cmd rejected");
        assert!(err.contains("Command"), "{err}");

        let notepad = render_tun_task_xml_exec(
            Path::new(r"C:\Windows\System32\notepad.exe"),
            &format!("--data \"{}\"", data_dir.display()),
            pin,
            USER_SID,
        );
        let err = verify_task_command(&notepad, launcher).expect_err("unsigned host rejected");
        assert!(err.contains("Command"), "{err}");

        let cmd_without_launcher = render_tun_task_xml_exec(
            &cmd_exe(),
            &format!("/c echo hi --data \"{}\"", data_dir.display()),
            pin,
            USER_SID,
        );
        let err =
            verify_task_command(&cmd_without_launcher, launcher).expect_err("cmd missing launcher");
        assert!(err.contains("protected launcher"), "{err}");

        let suffix = render_tun_task_xml_exec(
            &cmd_exe(),
            &format!(
                "/c start /b /wait \"\" \"{}.evil\" --data \"{}\"",
                launcher.display(),
                data_dir.display()
            ),
            pin,
            USER_SID,
        );
        let err = verify_task_command(&suffix, launcher).expect_err("suffix path");
        assert!(err.contains("protected launcher"), "{err}");
    }

    #[test]
    fn render_tun_run_vbs_embeds_launcher_and_escapes_quotes() {
        let vbs = render_tun_run_vbs(Path::new(r"C:\Program Files\ice-box\ice-tun-launcher.exe"));
        assert!(vbs.contains(r#"launcher = "C:\Program Files\ice-box\ice-tun-launcher.exe""#));
        assert!(vbs.contains("WScript.Shell"));
        assert!(vbs.contains("sh.Run(cmd, 0, True)"));
        let quoted = render_tun_run_vbs(Path::new(r#"C:\ice"box\ice-tun-launcher.exe"#));
        assert!(quoted.contains("ice\"\"box"));
    }

    #[test]
    fn task_xml_for_com_bstr_strips_utf16_encoding_declaration() {
        let pin = format_tun_task_pin(LAUNCHER, CORE);
        let xml = render_tun_task_xml(
            Path::new(r"C:\Program Files\ice-box\ice-tun-launcher.exe"),
            Path::new(r"C:\data"),
            &pin,
            USER_SID,
        );
        assert!(xml.contains("encoding=\"UTF-16\""));
        let com = task_xml_for_com_bstr(&xml);
        assert!(
            !com.contains("encoding="),
            "COM BSTR must not declare UTF-16: {com}"
        );
        assert!(com.contains("<?xml version=\"1.0\"?>"));
        assert_eq!(com, task_xml_for_com_bstr(&com), "idempotent");
    }

    #[test]
    fn read_last_tun_install_error_skips_missing_and_blank() {
        let dir = std::env::temp_dir().join(format!(
            "ice-tun-pin-install-err-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("last-install-error.txt");
        assert!(read_last_tun_install_error(&path).is_none());
        std::fs::write(&path, "   \n").expect("blank");
        assert!(read_last_tun_install_error(&path).is_none());
        std::fs::write(&path, "ITaskService::RegisterTask failed: 0x80041318\n").expect("write");
        assert_eq!(
            read_last_tun_install_error(&path).as_deref(),
            Some("ITaskService::RegisterTask failed: 0x80041318")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn protected_acl_icacls_args_never_recurse() {
        for directory in [false, true] {
            for users in [
                ProtectedUsersAccess::None,
                ProtectedUsersAccess::Read,
                ProtectedUsersAccess::ReadExecute,
            ] {
                let reset = icacls_reset_inheritance_args();
                let grant = icacls_grant_protected_args(directory, users);
                for args in [&reset, &grant] {
                    assert!(
                        args.iter()
                            .all(|a| !a.eq_ignore_ascii_case("/T") && !a.eq_ignore_ascii_case("/C")),
                        "protected ACL icacls must not use /T or /C (directory={directory:?} users={users:?}): {args:?}"
                    );
                }
                if directory {
                    assert!(
                        grant.iter().any(|a| a.contains("(OI)(CI)")),
                        "directory grant must be inheritable: {grant:?}"
                    );
                } else {
                    assert!(
                        grant
                            .iter()
                            .all(|a| !a.contains("(OI)") && !a.contains("(CI)")),
                        "file grant must not use directory inherit flags: {grant:?}"
                    );
                    assert!(
                        grant.iter().any(|a| a == &format!("{SID_SYSTEM}:F")),
                        "file grant must give SYSTEM FILE_READ_DATA: {grant:?}"
                    );
                    assert!(
                        grant
                            .iter()
                            .any(|a| a == &format!("{SID_ADMINISTRATORS}:F")),
                        "file grant must give Administrators FILE_READ_DATA: {grant:?}"
                    );
                }
            }
        }
        let none = icacls_grant_protected_args(true, ProtectedUsersAccess::None);
        assert!(
            none.iter().all(|a| !a.contains(SID_USERS)),
            "UsersAccess::None must omit Users: {none:?}"
        );
    }

    #[test]
    fn verify_task_command_rejects_multiple_exec_and_percent_data_dir() {
        let launcher = Path::new(r"C:\Program Files\ice-box\ice-tun-launcher.exe");
        let multi = format!(
            "<Task><Actions><Exec><Command>{}</Command><Arguments>--data \"C:\\data\"</Arguments></Exec><Exec><Command>C:\\evil.exe</Command></Exec></Actions></Task>",
            launcher.display()
        );
        assert!(verify_task_command(&multi, launcher).is_err());

        let tab_exec = format!(
            "<Task><Actions><Exec><Command>{}</Command><Arguments>--data \"C:\\data\"</Arguments></Exec><Exec\t><Command>C:\\evil.exe</Command></Exec></Actions></Task>",
            launcher.display()
        );
        assert!(verify_task_command(&tab_exec, launcher).is_err());

        let com_handler = format!(
            "<Task><Actions><Exec><Command>{}</Command><Arguments>--data \"C:\\data\"</Arguments></Exec><ComHandler><ClassId>{{00000000-0000-0000-0000-000000000000}}</ClassId></ComHandler></Actions></Task>",
            launcher.display()
        );
        assert!(verify_task_command(&com_handler, launcher).is_err());

        let vbs = render_tun_run_vbs(launcher);
        assert!(vbs.contains("trailingBs"));
        assert!(vbs.contains("String(trailingBs, \"\\\")"));

        let pct = render_tun_task_xml(
            launcher,
            Path::new(r"C:\Users\%TEMP%\icebox"),
            "ice-box-pin:aa:bb",
            USER_SID,
        );
        assert!(verify_task_command(&pct, launcher).is_err());
    }

    #[test]
    fn full_pin_covers_aux_dlls_and_run_script() {
        let dir = std::env::temp_dir().join(format!(
            "ice-tun-pin-aux-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let launcher = dir.join("ice-tun-launcher.exe");
        let core = dir.join("sing-box.exe");
        let vbs = dir.join(TUN_RUN_SCRIPT_NAME);
        let dll = dir.join("wintun.dll");
        std::fs::write(&launcher, b"l").unwrap();
        std::fs::write(&core, b"c").unwrap();
        std::fs::write(&vbs, b"v").unwrap();
        std::fs::write(&dll, b"d").unwrap();

        let rendered = format_tun_task_pin_full(
            &sha256_of_file(&launcher).unwrap(),
            &sha256_of_file(&core).unwrap(),
            &compute_aux_pin(&dir, true).unwrap(),
        );
        let parsed = parse_tun_task_pin(&rendered).expect("full pin");
        assert!(parsed.aux_sha256.is_some());
        assert!(pin_matches_files(&parsed, &launcher, &core).unwrap());

        std::fs::write(&vbs, b"tampered").unwrap();
        assert!(!pin_matches_files(&parsed, &launcher, &core).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
