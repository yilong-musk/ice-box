// SPDX-License-Identifier: GPL-3.0-or-later

//! Elevated launcher for the Windows TUN core (scheduled-task elevation).
//!
//! A scheduled task, created once from an elevated context, runs this binary
//! with the highest-privilege token. The launcher spawns the bundled sing-box,
//! writes the child pid to the handshake pid file, and waits on a named stop
//! event: a graceful `CTRL_BREAK_EVENT` first (falling back to `taskkill /T`),
//! so sing-box removes its WFP filters and routes, then the forced `/F`
//! fallback. Before spawning it checks the SHA-256 pin stored in the task
//! description and refuses a replaced binary.
//!
//! `--data <dir>` runs the core, `--install --data <dir> --user-sid <sid>`
//! performs the one-time UAC setup, `--delete-task` removes task and copies.
//! See `docs/tun.md` ("Windows") for the elevation model.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(target_os = "windows")]
mod acl;
#[cfg(target_os = "windows")]
mod stop_event;
#[cfg(target_os = "windows")]
mod task_com;

#[cfg(target_os = "windows")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::process::{Command, Stdio};
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
const POLL_INTERVAL: Duration = Duration::from_millis(100);
#[cfg(target_os = "windows")]
const TERM_GRACE: Duration = Duration::from_secs(5);
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(target_os = "windows")]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(target_os = "windows")]
const LOG_CAP_EVERY: Duration = Duration::from_secs(60);

#[cfg(target_os = "windows")]
struct Args {
    binary: PathBuf,
    config: PathBuf,
    log: PathBuf,
    pidfile: PathBuf,
}

#[cfg(target_os = "windows")]
fn args_from_data_dir(data_dir: PathBuf) -> Option<Args> {
    if data_dir.as_os_str().is_empty() {
        return None;
    }
    let exe_dir = std::env::current_exe().ok()?.parent().map(PathBuf::from)?;
    let program_data = ice_tun_pin::program_data_dir();
    Some(Args {
        binary: exe_dir.join("sing-box.exe"),
        config: data_dir.join("config.json"),
        log: ice_tun_pin::protected_core_log_path(&program_data),
        pidfile: ice_tun_pin::protected_pidfile_path(&program_data),
    })
}

#[cfg(target_os = "windows")]
fn taskkill(pid: u32, forced: bool) {
    use std::os::windows::process::CommandExt;
    let mut command = Command::new(ice_tun_pin::system32_tool("taskkill.exe"));
    command
        .args(["/PID", &pid.to_string(), "/T"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    if forced {
        command.arg("/F");
    }
    let _ = command.status();
}

#[cfg(target_os = "windows")]
fn schtasks_cmd() -> Command {
    Command::new(ice_tun_pin::system32_tool("schtasks.exe"))
}

#[cfg(target_os = "windows")]
fn silent_schtasks(command: &mut Command) -> i32 {
    use std::os::windows::process::CommandExt;
    match command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
    {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => 1,
    }
}

#[cfg(target_os = "windows")]
fn pid_matches_image(pid: u32, expected_image: &Path) -> bool {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: query-only handle closed below.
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
        // SAFETY: `buf` and `size` describe one writable array owned by this scope.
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

#[cfg(target_os = "windows")]
fn other_protected_launcher_running(expected: &Path, self_pid: u32) -> bool {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let expected_name = expected
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ice-tun-launcher.exe");
    // SAFETY: no pointer arguments; invalid handle rejected next.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
        return false;
    }
    // SAFETY: `PROCESSENTRY32W` is a plain struct and `dwSize` is set before use.
    let mut entry = unsafe { std::mem::zeroed::<PROCESSENTRY32W>() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut running = false;
    let mut buf = [0u16; 4096];
    // SAFETY: `entry.dwSize` is initialized and `snapshot` is live.
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32ProcessID != self_pid {
            let exe_len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let exe_name = String::from_utf16_lossy(&entry.szExeFile[..exe_len]);
            if exe_name.eq_ignore_ascii_case(expected_name) {
                // SAFETY: query-only access; null skips the entry.
                let handle = unsafe {
                    OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID)
                };
                if !handle.is_null() {
                    let mut size = buf.len() as u32;
                    // SAFETY: `buf` and `size` describe one writable array owned by this scope.
                    if unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) }
                        != 0
                        && size > 0
                    {
                        let path = std::ffi::OsString::from_wide(&buf[..size as usize]);
                        if ice_tun_pin::command_matches_launcher(&path.to_string_lossy(), expected)
                        {
                            running = true;
                        }
                    }
                    // SAFETY: per-process handle closed once.
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                }
            }
        }
        if running {
            break;
        }
        // SAFETY: `entry` stays sized by `dwSize` and `snapshot` is live.
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    // SAFETY: snapshot handle closed once.
    unsafe {
        let _ = CloseHandle(snapshot);
    }
    running
}

#[cfg(target_os = "windows")]
fn wait_for_previous_tun_exit(timeout: Duration) -> bool {
    let program_data = ice_tun_pin::program_data_dir();
    let program_files = ice_tun_pin::program_files_dir();
    let pidfile = ice_tun_pin::protected_pidfile_path(&program_data);
    let protected_launcher = ice_tun_pin::protected_launcher_path(&program_files);
    let protected_core = ice_tun_pin::protected_bin_dir(&program_files).join("sing-box.exe");
    let self_pid = std::process::id();
    let is_running = || {
        let core_running = std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .is_some_and(|pid| pid != 0 && pid_matches_image(pid, &protected_core));
        core_running || other_protected_launcher_running(&protected_launcher, self_pid)
    };
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !is_running() {
            return true;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    !is_running()
}

#[cfg(target_os = "windows")]
fn stop_existing_task_gracefully() {
    stop_event::signal_existing_stop_event();
    if !wait_for_previous_tun_exit(TERM_GRACE) {
        let _ = silent_schtasks(schtasks_cmd().args(["/End", "/TN", ice_tun_pin::TUN_TASK_NAME]));
        let _ = wait_for_previous_tun_exit(Duration::from_secs(2));
    }
}

#[cfg(target_os = "windows")]
fn delete_task() -> i32 {
    stop_existing_task_gracefully();
    let code =
        silent_schtasks(schtasks_cmd().args(["/Delete", "/TN", ice_tun_pin::TUN_TASK_NAME, "/F"]));
    acl::remove_protected_tree(&ice_tun_pin::protected_bin_dir(
        &ice_tun_pin::program_files_dir(),
    ));
    acl::remove_protected_tree(&ice_tun_pin::protected_data_dir(
        &ice_tun_pin::program_data_dir(),
    ));
    code
}

#[cfg(target_os = "windows")]
fn write_install_error(detail: &str) {
    let path = ice_tun_pin::protected_install_error_path(&ice_tun_pin::program_data_dir());
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, format!("{detail}\n"));
    let _ = acl::apply_acl(&path, false, acl::UsersAccess::Read);
}

#[cfg(target_os = "windows")]
fn clear_install_error() {
    let path = ice_tun_pin::protected_install_error_path(&ice_tun_pin::program_data_dir());
    let _ = std::fs::remove_file(path);
}

#[cfg(target_os = "windows")]
fn write_run_error(program_data: &Path, detail: &str) {
    let path = ice_tun_pin::protected_run_error_path(program_data);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, format!("{detail}\n"));
    let _ = acl::apply_acl(&path, false, acl::UsersAccess::Read);
}

#[cfg(target_os = "windows")]
fn clear_run_error(program_data: &Path) {
    let path = ice_tun_pin::protected_run_error_path(program_data);
    let _ = std::fs::remove_file(path);
}

/// Stop and delete a leftover `ice-box-tun` *before* protected copies are
/// replaced. Updating a Highest-privilege task whose `Command` exe was
/// already wiped (the ProgramData → Program Files migration) fails closed.
#[cfg(target_os = "windows")]
fn remove_leftover_task() {
    stop_existing_task_gracefully();
    let _ =
        silent_schtasks(schtasks_cmd().args(["/Delete", "/TN", ice_tun_pin::TUN_TASK_NAME, "/F"]));
    std::thread::sleep(Duration::from_millis(300));
}

/// Admin-owned UTF-16 LE + BOM file under the protected private dir, then
/// `schtasks /Create /XML /F`. The file is deleted after import so a
/// user-writable XML is never the registration source.
#[cfg(target_os = "windows")]
fn register_task_schtasks_xml(xml: &str, private_dir: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let xml_path = private_dir.join("ice-box-tun.xml");
    std::fs::write(&xml_path, ice_tun_pin::encode_utf16_le_bom(xml))
        .map_err(|err| format!("write {}: {err}", xml_path.display()))?;
    let _ = acl::apply_acl(&xml_path, false, acl::UsersAccess::None);
    let _ = acl::set_owner_administrators(&xml_path, false);
    let output = schtasks_cmd()
        .args(["/Create", "/TN", ice_tun_pin::TUN_TASK_NAME, "/XML"])
        .arg(&xml_path)
        .arg("/F")
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|err| format!("spawn schtasks /Create /XML: {err}"))?;
    let _ = std::fs::remove_file(&xml_path);
    if output.status.success() {
        Ok(())
    } else {
        let stdout = ice_tun_pin::decode_schtasks_output(&output.stdout);
        let stderr = ice_tun_pin::decode_schtasks_output(&output.stderr);
        Err(format!(
            "schtasks /Create /XML exited {}: {} {}",
            output.status.code().unwrap_or(-1),
            stdout.trim(),
            stderr.trim()
        ))
    }
}

#[cfg(target_os = "windows")]
fn register_ice_box_tun_task(xml: &str, run_dir: &Path) -> Result<(), String> {
    let com_xml = ice_tun_pin::task_xml_for_com_bstr(xml);
    match task_com::register_task_xml(&com_xml) {
        Ok(()) => Ok(()),
        Err(com_err) => {
            register_task_schtasks_xml(xml, run_dir).map_err(|sch| format!("{com_err}; {sch}"))
        }
    }
}

#[cfg(target_os = "windows")]
fn install_protected(data_dir: &Path, user_sid: &str) -> i32 {
    match install_protected_inner(data_dir, user_sid) {
        Ok(()) => {
            clear_install_error();
            0
        }
        Err(err) => {
            write_install_error(&err);
            eprintln!("{err}");
            2
        }
    }
}

#[cfg(target_os = "windows")]
fn install_protected_inner(data_dir: &Path, user_sid: &str) -> Result<(), String> {
    if data_dir.as_os_str().is_empty() || !ice_tun_pin::is_windows_sid(user_sid) {
        return Err("install requires --data <dir> and --user-sid <SID>".into());
    }
    ice_tun_pin::validate_windows_data_dir(data_dir)?;
    let exe = std::env::current_exe().map_err(|err| format!("resolve own executable: {err}"))?;
    let src_dir = exe
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("helper path {} has no parent", exe.display()))?;
    let core_src = src_dir.join("sing-box.exe");
    if !core_src.is_file() {
        return Err(format!("sing-box.exe not found next to {}", exe.display()));
    }

    remove_leftover_task();
    acl::remove_protected_tree(&ice_tun_pin::legacy_protected_bin_dir(
        &ice_tun_pin::program_data_dir(),
    ));

    let program_files = ice_tun_pin::program_files_dir();
    let program_data = ice_tun_pin::program_data_dir();
    let bin_dir = ice_tun_pin::protected_bin_dir(&program_files);
    let data_root = ice_tun_pin::protected_data_dir(&program_data);
    let run_dir = ice_tun_pin::protected_run_dir(&program_data);
    let private_dir = ice_tun_pin::protected_private_dir(&program_data);
    acl::wipe_and_create_dir(&bin_dir, acl::UsersAccess::ReadExecute)
        .map_err(|()| format!("create protected bin dir {}", bin_dir.display()))?;
    acl::wipe_and_create_dir(&data_root, acl::UsersAccess::Read)
        .map_err(|()| format!("create protected data dir {}", data_root.display()))?;
    acl::wipe_and_create_dir(&run_dir, acl::UsersAccess::Read)
        .map_err(|()| format!("create protected run dir {}", run_dir.display()))?;
    acl::wipe_and_create_dir(&private_dir, acl::UsersAccess::None)
        .map_err(|()| format!("create protected private dir {}", private_dir.display()))?;

    let dest_launcher = ice_tun_pin::protected_launcher_path(&program_files);
    let dest_core = bin_dir.join("sing-box.exe");
    acl::copy_protected_file(&exe, &dest_launcher, acl::UsersAccess::ReadExecute)
        .map_err(|()| format!("copy launcher to {}", dest_launcher.display()))?;
    acl::copy_protected_file(&core_src, &dest_core, acl::UsersAccess::ReadExecute)
        .map_err(|()| format!("copy core to {}", dest_core.display()))?;
    for name in ["libcronet.dll", "wintun.dll"] {
        let src = src_dir.join(name);
        if src.is_file() {
            let dest = bin_dir.join(name);
            acl::copy_protected_file(&src, &dest, acl::UsersAccess::ReadExecute)
                .map_err(|()| format!("copy {name} to {}", dest.display()))?;
        }
    }
    write_resources_pointer(&bin_dir, &src_dir)
        .map_err(|()| "write resources-dir.txt".to_string())?;
    let launcher_sha = ice_tun_pin::sha256_of_file(&dest_launcher)?;
    let core_sha = ice_tun_pin::sha256_of_file(&dest_core)?;
    register_ice_box_tun_task_with_host_fallback(
        &dest_launcher,
        data_dir,
        &launcher_sha,
        &core_sha,
        user_sid,
        &private_dir,
    )
}

/// Windows 11 Task Scheduler has been observed to reject an unsigned
/// `ice-tun-launcher.exe` as `Exec/Command` (`0x80004005`) while still
/// accepting Microsoft-signed hosts. Try the launcher first, then GUI
/// `wscript.exe`. Do not fall back to PowerShell or `cmd.exe`.
#[cfg(target_os = "windows")]
fn register_ice_box_tun_task_with_host_fallback(
    dest_launcher: &Path,
    data_dir: &Path,
    launcher_sha: &str,
    core_sha: &str,
    user_sid: &str,
    private_dir: &Path,
) -> Result<(), String> {
    let mut errors: Vec<String> = Vec::new();
    let bin_dir = dest_launcher
        .parent()
        .ok_or_else(|| format!("launcher path {} has no parent", dest_launcher.display()))?;

    let direct_aux = ice_tun_pin::compute_aux_pin(bin_dir, true)?;
    let direct_pin = ice_tun_pin::format_tun_task_pin_full(launcher_sha, core_sha, &direct_aux);
    let direct = ice_tun_pin::render_tun_task_xml(dest_launcher, data_dir, &direct_pin, user_sid);
    match register_ice_box_tun_task(&direct, private_dir) {
        Ok(()) => return Ok(()),
        Err(err) => errors.push(format!("direct launcher: {err}")),
    }

    remove_leftover_task();
    let script = bin_dir.join(ice_tun_pin::TUN_RUN_SCRIPT_NAME);
    write_tun_run_script(&script, dest_launcher)?;
    let wscript_aux = ice_tun_pin::compute_aux_pin(bin_dir, true)?;
    let wscript_pin = ice_tun_pin::format_tun_task_pin_full(launcher_sha, core_sha, &wscript_aux);
    let wscript = ice_tun_pin::render_tun_task_xml_exec(
        &ice_tun_pin::wscript_exe(),
        &ice_tun_pin::wscript_task_arguments(&script, data_dir),
        &wscript_pin,
        user_sid,
    );
    match register_ice_box_tun_task(&wscript, private_dir) {
        Ok(()) => Ok(()),
        Err(err) => {
            errors.push(format!("wscript wrapper: {err}"));
            remove_leftover_task();
            Err(errors.join("; "))
        }
    }
}

#[cfg(target_os = "windows")]
fn write_tun_run_script(script: &Path, launcher: &Path) -> Result<(), String> {
    std::fs::write(script, ice_tun_pin::render_tun_run_vbs(launcher))
        .map_err(|err| format!("write {}: {err}", script.display()))?;
    acl::apply_acl(script, false, acl::UsersAccess::ReadExecute)
        .map_err(|()| format!("acl {}", script.display()))?;
    acl::set_owner_administrators(script, false)
        .map_err(|()| format!("owner {}", script.display()))?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn write_resources_pointer(bin_dir: &Path, resources: &Path) -> Result<(), ()> {
    let path = bin_dir.join("resources-dir.txt");
    std::fs::write(&path, resources.to_string_lossy().as_bytes()).map_err(|_| ())?;
    acl::apply_acl(&path, false, acl::UsersAccess::None)?;
    acl::set_owner_administrators(&path, false)
}

#[cfg(target_os = "windows")]
fn read_resources_pointer(program_files: &Path) -> Option<PathBuf> {
    let path = ice_tun_pin::protected_bin_dir(program_files).join("resources-dir.txt");
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

#[cfg(target_os = "windows")]
fn run() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match ice_tun_pin::parse_launcher_command(&argv) {
        Some(ice_tun_pin::LauncherCommand::Install { data_dir, user_sid }) => {
            install_protected(&data_dir, &user_sid)
        }
        Some(ice_tun_pin::LauncherCommand::DeleteTask) => delete_task(),
        Some(ice_tun_pin::LauncherCommand::Run { data_dir }) => {
            let Some(args) = args_from_data_dir(data_dir) else {
                return 2;
            };
            run_core(args)
        }
        None => {
            eprintln!(
                "usage: ice-tun-launcher --data <app-data-dir>\n       ice-tun-launcher --install --data <app-data-dir> --user-sid <sid>\n       ice-tun-launcher --delete-task"
            );
            2
        }
    }
}

#[cfg(target_os = "windows")]
fn cap_core_log(path: &std::path::Path) {
    const MAX_BYTES: u64 = 20 * 1024 * 1024;
    const KEEP: u32 = 3;
    let oversized = std::fs::metadata(path)
        .map(|m| m.len() > MAX_BYTES)
        .unwrap_or(false);
    if oversized {
        let _ = retain_log_tail(path, MAX_BYTES);
    }
    let rotated = |n: u32| {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{n}"));
        match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
            _ => std::path::PathBuf::from(name),
        }
    };
    for i in 1..=KEEP {
        let _ = std::fs::remove_file(rotated(i));
    }
}

/// Keep in sync with `ice_core::trim_log_file`.
#[cfg(target_os = "windows")]
fn retain_log_tail(path: &std::path::Path, max_bytes: u64) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};

    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let len = file.metadata()?.len();
    let start = if len <= 1 {
        0
    } else {
        let drop = (max_bytes / 4).max(1);
        let over = len.saturating_sub(max_bytes);
        drop.max(over).min(len - 1)
    };
    let kept = if start == 0 || len <= 1 {
        file.seek(SeekFrom::Start(0))?;
        let mut all = Vec::new();
        file.read_to_end(&mut all)?;
        all
    } else {
        let at_line_start = {
            file.seek(SeekFrom::Start(start - 1))?;
            let mut prev = [0u8; 1];
            file.read_exact(&mut prev)?;
            prev[0] == b'\n'
        };
        file.seek(SeekFrom::Start(start))?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail)?;
        if !at_line_start {
            if let Some(i) = tail.iter().position(|&b| b == b'\n') {
                if i + 1 < tail.len() {
                    tail.drain(..=i);
                }
            }
        }
        tail
    };
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&kept)?;
    file.flush()?;
    Ok(())
}

#[cfg(target_os = "windows")]
struct KillOnCloseJob(windows_sys::Win32::Foundation::HANDLE);

#[cfg(target_os = "windows")]
impl KillOnCloseJob {
    fn create_and_assign(child: &std::process::Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        // SAFETY: creating an anonymous job object with default security attributes.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return None;
        }
        // SAFETY: `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is a plain C struct.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is valid and sized by `size_of`.
        let set_ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if set_ok == 0 {
            // SAFETY: `job` is a live handle owned by this function.
            unsafe {
                let _ = CloseHandle(job);
            }
            return None;
        }
        // SAFETY: `job` and `child.as_raw_handle()` are valid OS handles.
        let assigned = unsafe { AssignProcessToJobObject(job, child.as_raw_handle() as _) };
        if assigned == 0 {
            // SAFETY: `job` is closed on error.
            unsafe {
                let _ = CloseHandle(job);
            }
            return None;
        }
        Some(Self(job))
    }
}

#[cfg(target_os = "windows")]
impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        if !self.0.is_null() {
            // SAFETY: `self.0` is owned exclusively by `Self` and closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn write_pidfile_atomic(pidfile: &Path, pid: u32) -> std::io::Result<()> {
    let tmp = pidfile.with_extension("pid.tmp");
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(&tmp, format!("{pid}\n"))?;
    let _ = acl::apply_acl(&tmp, false, acl::UsersAccess::Read);
    let _ = std::fs::remove_file(pidfile);
    if let Err(err) = std::fs::rename(&tmp, pidfile) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn run_core(args: Args) -> i32 {
    let program_files = ice_tun_pin::program_files_dir();
    let program_data = ice_tun_pin::program_data_dir();
    // Clear any stale handshake / run-error immediately so the app cannot
    // observe an old PID or old diagnostic across a fresh `/Run`.
    let _ = std::fs::remove_file(&args.pidfile);
    clear_run_error(&program_data);

    let fail = |msg: String| -> i32 {
        write_run_error(&program_data, &msg);
        eprintln!("{msg}");
        2
    };

    let Ok(exe) = std::env::current_exe() else {
        return fail("cannot resolve launcher executable path".into());
    };
    if !ice_tun_pin::path_is_protected_launcher(&exe, &program_files) {
        return fail(format!(
            "refusing to run {} (not the protected Program Files launcher)",
            exe.display()
        ));
    }
    if !args.binary.is_file() {
        return fail(format!(
            "sing-box binary not found at {}",
            args.binary.display()
        ));
    }
    if let Err(err) = verify_pinned_core(&args.binary) {
        return fail(err);
    }
    let protected_config =
        match sanitize_user_config(&args.config, &args.log, &program_data, &program_files) {
            Ok(path) => path,
            Err(err) => return fail(err),
        };
    if let Some(parent) = args.log.parent() {
        if !parent.exists() {
            return fail(format!("protected log dir missing {}", parent.display()));
        }
    }
    cap_core_log(&args.log);

    let stop = match stop_event::StopEvent::create() {
        Ok(stop) => stop,
        Err(err) => return fail(format!("cannot create the TUN stop event: {err}")),
    };

    use std::os::windows::process::CommandExt;

    // Create the protected log and apply the read ACL once, before any spawn
    // attempt. Each attempt then reopens it because a failed spawn consumes
    // the redirected stdio handles.
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&args.log)
    {
        Ok(log) => drop(log),
        Err(err) => return fail(format!("open core log {}: {err}", args.log.display())),
    }
    let _ = acl::apply_acl(&args.log, false, acl::UsersAccess::Read);
    let spawn_core = || -> std::io::Result<std::process::Child> {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&args.log)
            .map_err(|err| {
                std::io::Error::new(
                    err.kind(),
                    format!("open core log {}: {err}", args.log.display()),
                )
            })?;
        let log_err = log
            .try_clone()
            .map_err(|err| std::io::Error::new(err.kind(), format!("clone log handle: {err}")))?;
        Command::new(&args.binary)
            .arg("run")
            .arg("-c")
            .arg(&protected_config)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
            .spawn()
    };
    let mut child = match ice_spawn::spawn_with_lock_retry(spawn_core) {
        Ok(child) => child,
        Err(err) => {
            return fail(format!(
                "spawn {} run -c {}: {err}",
                args.binary.display(),
                protected_config.display()
            ));
        }
    };
    let _job = KillOnCloseJob::create_and_assign(&child);
    let pid = child.id();
    if let Err(err) = write_pidfile_atomic(&args.pidfile, pid) {
        let _ = child.kill();
        return fail(format!("write pid file {}: {err}", args.pidfile.display()));
    }

    let mut last_cap = Instant::now();
    loop {
        if stop.wait_signaled(POLL_INTERVAL.as_millis() as u32) {
            graceful_stop(pid);
            let deadline = Instant::now() + TERM_GRACE;
            while Instant::now() < deadline {
                if child.try_wait().ok().flatten().is_some() {
                    break;
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            if child.try_wait().ok().flatten().is_none() {
                taskkill(pid, true);
                let _ = child.kill();
            }
            break;
        }
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        if last_cap.elapsed() >= LOG_CAP_EVERY {
            cap_core_log(&args.log);
            last_cap = Instant::now();
        }
    }
    let _ = child.wait();
    let _ = std::fs::remove_file(&args.pidfile);
    0
}

/// Read the user-writable config, sanitise it, write to the admin-only
/// `run\private` subdir under ProgramData.
#[cfg(target_os = "windows")]
fn sanitize_user_config(
    user_config: &Path,
    core_log: &Path,
    program_data: &Path,
    program_files: &Path,
) -> Result<PathBuf, String> {
    if !user_config.is_file() {
        return Err(format!("config not found at {}", user_config.display()));
    }
    let raw = ice_config_guard::read_config_file(user_config).map_err(|err| err.to_string())?;
    let mut cfg: serde_json::Value =
        serde_json::from_slice(&raw).map_err(|err| format!("config is not JSON: {err}"))?;
    let data_dir = user_config
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let resources_dir = read_resources_pointer(program_files).unwrap_or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| data_dir.clone())
    });
    let run_dir = ice_tun_pin::protected_run_dir(program_data);
    if !run_dir.is_dir() {
        return Err(format!("protected run dir missing {}", run_dir.display()));
    }
    let private_dir = ice_tun_pin::protected_private_dir(program_data);
    let private_ok = std::fs::symlink_metadata(&private_dir)
        .is_ok_and(|meta| meta.is_dir() && !acl::is_reparse_point(&meta));
    if !private_ok {
        acl::wipe_and_create_dir(&private_dir, acl::UsersAccess::None)
            .map_err(|()| format!("create protected private dir {}", private_dir.display()))?;
    } else {
        acl::apply_acl(&private_dir, true, acl::UsersAccess::None)
            .map_err(|()| format!("restrict ACL on {}", private_dir.display()))?;
    }
    let dest = private_dir.join("config.json");
    let staging = private_dir.join("rule-sets");
    let ctx = ice_config_guard::GuardContext {
        data_dir,
        resources_dir,
        log_output: Some(core_log.to_path_buf()),
        cache_file_path: Some(private_dir.join("cache.db")),
        rule_set_staging_dir: Some(staging.clone()),
    };
    ice_config_guard::sanitize_for_elevated_core(&mut cfg, &ctx).map_err(|err| err.to_string())?;
    let bytes = serde_json::to_vec(&cfg).map_err(|err| format!("encode config: {err}"))?;
    std::fs::write(&dest, bytes).map_err(|err| format!("write {}: {err}", dest.display()))?;
    acl::apply_acl(&dest, false, acl::UsersAccess::None)
        .map_err(|()| format!("restrict ACL on {}: failed", dest.display()))?;
    if staging.is_dir() {
        acl::apply_acl(&staging, true, acl::UsersAccess::None)
            .map_err(|()| format!("restrict ACL on {}: failed", staging.display()))?;
    }
    Ok(dest)
}

/// Refuse to spawn a replaced `sing-box.exe`: the expected hash lives in the
/// elevated scheduled task, which an unelevated process cannot rewrite.
#[cfg(target_os = "windows")]
fn verify_pinned_core(core: &std::path::Path) -> Result<(), String> {
    let xml = query_task_xml()?;
    let pin = ice_tun_pin::extract_tun_task_pin_from_xml(&xml).ok_or_else(|| {
        "TUN scheduled task is missing the binary pin; refusing to start".to_string()
    })?;
    if pin.aux_sha256.is_none() {
        return Err(
            "TUN scheduled task pin is missing auxiliary runtime file hashes; re-run elevation setup"
                .to_string(),
        );
    }
    let exe = std::env::current_exe().map_err(|err| format!("current exe: {err}"))?;
    ice_tun_pin::verify_task_command(&xml, &exe)?;
    if !ice_tun_pin::pin_matches_files(&pin, &exe, core)? {
        return Err(format!(
            "launcher or {} does not match the scheduled-task sha256 pin; refusing to start",
            core.display()
        ));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn query_task_xml() -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    let output = schtasks_cmd()
        .args(["/Query", "/TN", ice_tun_pin::TUN_TASK_NAME, "/XML"])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|err| format!("query TUN scheduled task: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "query TUN scheduled task failed (exit {})",
            output.status.code().unwrap_or(-1)
        ));
    }
    Ok(ice_tun_pin::decode_schtasks_output(&output.stdout))
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn ignore_ctrl_signal(ctrl_type: u32) -> i32 {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};
    i32::from(ctrl_type == CTRL_BREAK_EVENT || ctrl_type == CTRL_C_EVENT)
}

/// Deliver `CTRL_BREAK_EVENT` to `sing-box.exe`'s process group so Go's signal
/// handler removes its strict-route WFP filters and Wintun adapter cleanly.
/// Falls back to `taskkill /PID /T` if console attachment fails.
#[cfg(target_os = "windows")]
fn graceful_stop(pid: u32) {
    use windows_sys::Win32::System::Console::{
        AttachConsole, FreeConsole, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler,
        CTRL_BREAK_EVENT,
    };

    // SAFETY: `ice-tun-launcher` is GUI-subsystem (no console); attaching to
    // the child's hidden console, ignoring CTRL_BREAK in this process, sending
    // CTRL_BREAK_EVENT to `pid`'s process group, and detaching leaves the
    // launcher alive while sing-box shuts down cleanly.
    let sent = unsafe {
        if AttachConsole(pid) != 0 {
            let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_signal), 1);
            let ok = GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) != 0;
            std::thread::sleep(Duration::from_millis(50));
            let _ = FreeConsole();
            let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_signal), 0);
            ok
        } else {
            false
        }
    };
    if !sent {
        taskkill(pid, false);
    }
}

#[cfg(not(target_os = "windows"))]
fn run() -> i32 {
    eprintln!("ice-tun-launcher is Windows-only");
    2
}

fn main() {
    std::process::exit(run());
}
