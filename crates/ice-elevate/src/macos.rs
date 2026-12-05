// SPDX-License-Identifier: GPL-3.0-or-later

//! AuthorizationServices FFI (macOS only).
//!
//! Uses the deprecated-but-functional `AuthorizationExecuteWithPrivileges`
//! root-execution path (see `crate::lib` for the rationale). The Security
//! framework is linked via the `#[link]` attribute; no third-party crate is
//! involved.

use std::ffi::CString;
use std::io::{ErrorKind, Read};
use std::os::unix::io::FromRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

use libc::{c_char, c_int, c_void};

use crate::{ElevateError, ElevateOutcome};

/// `errAuthorizationCanceled`
const ERR_AUTHORIZATION_CANCELED: c_int = -60006;

/// How long the elevated tool may take to finish before the caller gives up.
/// The installer normally completes in a few seconds (one `launchctl
/// bootstrap`); a hung tool must not leave the caller blocked forever with no
/// cancel path.
const ELEVATED_TOOL_TIMEOUT: Duration = Duration::from_secs(60);

/// Right name that lets a normal user authorize with an admin password.
const RIGHT_ADMIN: &[u8] = b"system.privilege.admin\0";

const FLAG_DEFAULTS: u32 = 0;
const FLAG_INTERACTION_ALLOWED: u32 = 1 << 0;
const FLAG_EXTEND_RIGHTS: u32 = 1 << 1;

type AuthorizationRef = *mut c_void;
type OSStatus = c_int;

#[repr(C)]
struct AuthorizationItem {
    name: *const c_char,
    /// `size_t` in the SDK headers — must be pointer-width, not u32.
    value_length: usize,
    value: *mut c_void,
    flags: u32,
}

#[repr(C)]
struct AuthorizationRights {
    count: u32,
    items: *mut AuthorizationItem,
}

/// Layout locks against the SDK headers (64-bit): `AuthorizationItem` is
/// `{ const char*; size_t; void*; uint32 }` → 32 bytes; `AuthorizationRights`
/// is `{ uint32; pad; items* }` → 16 bytes. A wrong layout crashes inside
/// `xpc_data_create` (`_xpc_api_misuse`) when the framework reads past the
/// struct.
const _: () = assert!(std::mem::size_of::<AuthorizationItem>() == 32);
const _: () = assert!(std::mem::size_of::<AuthorizationRights>() == 16);

#[link(name = "Security", kind = "framework")]
extern "C" {
    fn AuthorizationCreate(
        rights: *const AuthorizationRights,
        environment: *const AuthorizationRights,
        flags: u32,
        authorization: *mut AuthorizationRef,
    ) -> OSStatus;

    fn AuthorizationCopyRights(
        authorization: AuthorizationRef,
        rights: *const AuthorizationRights,
        environment: *const AuthorizationRights,
        flags: u32,
        authorized_rights: *mut *mut AuthorizationRights,
    ) -> OSStatus;

    fn AuthorizationExecuteWithPrivileges(
        authorization: AuthorizationRef,
        path_to_tool: *const c_char,
        options: u32,
        arguments: *mut *mut c_char,
        communications_pipe: *mut *mut libc::FILE,
    ) -> OSStatus;

    fn AuthorizationFree(authorization: AuthorizationRef, flags: u32) -> OSStatus;
}

/// Build the NULL-terminated argv array; the `CString`s must stay alive for
/// the duration of the call (the caller keeps both in scope together).
fn argv_pointers(strings: &[CString]) -> Vec<*mut c_char> {
    let mut raw: Vec<*mut c_char> = strings.iter().map(|s| s.as_ptr() as *mut c_char).collect();
    raw.push(std::ptr::null_mut());
    raw
}

extern "C" {
    fn proc_listchildpids(ppid: c_int, buffer: *mut c_void, buffersize: c_int) -> c_int;
}

// Stable 64-bit Darwin `struct kinfo_proc` ABI (arm64 + x86_64):
// `sizeof == 648`, `kp_proc.p_comm` at offset 243 (`char[17]`).
const KINFO_PROC_SIZE: usize = 648;
const KINFO_P_COMM_OFFSET: usize = 243;
const KINFO_P_COMM_LEN: usize = 17;
const _: () = assert!(std::mem::size_of::<usize>() == 8);

#[repr(C, align(8))]
struct KinfoProcBuf([u8; KINFO_PROC_SIZE]);

fn child_process_comm(pid: libc::pid_t) -> Option<String> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let mut buf = KinfoProcBuf([0u8; KINFO_PROC_SIZE]);
    let mut size = KINFO_PROC_SIZE;
    // SAFETY: `mib` has 4 elements and `buf` is 8-byte aligned for `KINFO_PROC_SIZE` bytes.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.0.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size < KINFO_PROC_SIZE {
        return None;
    }
    let slice = &buf.0[KINFO_P_COMM_OFFSET..KINFO_P_COMM_OFFSET + KINFO_P_COMM_LEN];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    Some(String::from_utf8_lossy(&slice[..end]).into_owned())
}

fn tool_comm_name(tool: &Path) -> Option<String> {
    const MAXCOMLEN: usize = 16;
    let name = tool.file_name()?.to_str()?;
    if name.is_empty() {
        return None;
    }
    let mut end = name.len().min(MAXCOMLEN);
    while end > 0 && !name.is_char_boundary(end) {
        end -= 1;
    }
    Some(name[..end].to_string())
}

fn direct_trampoline_child_pids(tool_comm: Option<&str>) -> Vec<libc::pid_t> {
    // SAFETY: `getpid` has no arguments and no failure mode.
    let self_pid = unsafe { libc::getpid() };
    let mut cap = 64usize;
    let pids = loop {
        let mut buf = vec![0 as libc::pid_t; cap];
        let buf_bytes = (buf.len() * std::mem::size_of::<libc::pid_t>()) as c_int;
        // SAFETY: `buf` is writable for `buf_bytes` bytes; `proc_listchildpids` returns PID count.
        let count = unsafe { proc_listchildpids(self_pid, buf.as_mut_ptr().cast(), buf_bytes) };
        if count <= 0 {
            return Vec::new();
        }
        let count = (count as usize).min(buf.len());
        if count < cap || cap >= 1024 {
            buf.truncate(count);
            break buf;
        }
        cap *= 2;
    };
    let mut matches = Vec::new();
    for pid in pids {
        if pid <= 0 {
            continue;
        }
        let Some(comm) = child_process_comm(pid) else {
            continue;
        };
        if comm.contains("authtr") || tool_comm.is_some_and(|expected| comm == expected) {
            matches.push(pid);
        }
    }
    matches
}

/// Reap only the AuthorizationServices trampoline child (never `waitpid(-1)`,
/// which would steal unrelated multi-threaded child exits like `sing-box`).
fn reap_trampoline(tool_comm: Option<&str>) {
    for _ in 0..25 {
        let targets = direct_trampoline_child_pids(tool_comm);
        if targets.is_empty() {
            return;
        }
        let mut remaining = false;
        for pid in targets {
            let mut status: c_int = 0;
            // SAFETY: `pid` is a specific trampoline child pid and `status` is local.
            let waited = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            if waited == 0 {
                remaining = true;
            }
        }
        if !remaining {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn read_output(pipe: *mut libc::FILE, tool_comm: Option<&str>) -> Result<String, ElevateError> {
    // SAFETY: `pipe` is a valid `FILE*` owned by this function.
    let raw_fd = unsafe { libc::fileno(pipe) };
    let (dup_fd, dup_err) = if raw_fd >= 0 {
        // SAFETY: `raw_fd` is open while `pipe` is live.
        let fd = unsafe { libc::dup(raw_fd) };
        let err = (fd < 0).then(std::io::Error::last_os_error);
        (fd, err)
    } else {
        (-1, None)
    };
    // Always close the stdio stream to release its buffer and struct.
    // SAFETY: `pipe` came from `AuthorizationExecuteWithPrivileges` and is closed once here.
    unsafe {
        libc::fclose(pipe);
    }
    if raw_fd < 0 {
        return Err(ElevateError::Io("authorization pipe has no fd".into()));
    }
    if dup_fd < 0 {
        let err = dup_err.unwrap_or_else(std::io::Error::last_os_error);
        return Err(ElevateError::Io(format!("dup authorization pipe: {err}")));
    }
    // SAFETY: `dup_fd` is a newly duplicated descriptor owned solely by `file`.
    let mut file = unsafe { std::fs::File::from_raw_fd(dup_fd) };
    // SAFETY: `dup_fd` is owned by `file` in this scope.
    let flags = unsafe { libc::fcntl(dup_fd, libc::F_GETFL) };
    if flags >= 0 {
        // SAFETY: `dup_fd` is owned by `file` in this scope.
        unsafe {
            libc::fcntl(dup_fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
    let deadline = Instant::now() + ELEVATED_TOOL_TIMEOUT;
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(ElevateError::Io(format!("read pipe: {e}"))),
        }
        if Instant::now() >= deadline {
            return Err(ElevateError::Io(format!(
                "elevated tool did not finish within {} s",
                ELEVATED_TOOL_TIMEOUT.as_secs()
            )));
        }
        let wait_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(100) as c_int;
        let mut pollfd = libc::pollfd {
            fd: dup_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pollfd` is plain integers and `dup_fd` stays open until `file` drops.
        unsafe {
            libc::poll(&mut pollfd, 1, wait_ms);
        }
    }
    drop(file);
    reap_trampoline(tool_comm);
    let output = String::from_utf8_lossy(&bytes).to_string();
    Ok(output.trim_end().to_string())
}

fn status_message(context: &str, status: OSStatus) -> String {
    if status == ERR_AUTHORIZATION_CANCELED {
        return format!("{context}: canceled by user");
    }
    format!("{context}: OSStatus {status}")
}

pub fn run_as_admin(tool: &Path, args: &[&str]) -> Result<ElevateOutcome, ElevateError> {
    let tool_c = CString::new(tool.as_os_str().as_encoded_bytes())
        .map_err(|_| ElevateError::LaunchFailed("tool path contains NUL byte".into()))?;
    let argv_owned = args
        .iter()
        .map(|arg| {
            CString::new(*arg)
                .map_err(|_| ElevateError::LaunchFailed("argument contains NUL byte".into()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let argv = argv_pointers(&argv_owned);

    let mut auth: AuthorizationRef = std::ptr::null_mut();
    // SAFETY: `auth` is an out-parameter; a null reference is a documented input.
    let status = unsafe {
        AuthorizationCreate(std::ptr::null(), std::ptr::null(), FLAG_DEFAULTS, &mut auth)
    };
    if status != 0 {
        return Err(ElevateError::Denied(status_message(
            "AuthorizationCreate",
            status,
        )));
    }

    // One admin right; the dialog appears during CopyRights (interaction
    // allowed + extend rights).
    let mut item = AuthorizationItem {
        name: RIGHT_ADMIN.as_ptr() as *const c_char,
        value_length: 0,
        value: std::ptr::null_mut(),
        flags: 0,
    };
    let rights = AuthorizationRights {
        count: 1,
        items: &mut item,
    };

    // SAFETY: `rights` borrows `item`, which outlives the call.
    let copy_status = unsafe {
        AuthorizationCopyRights(
            auth,
            &rights,
            std::ptr::null(),
            FLAG_INTERACTION_ALLOWED | FLAG_EXTEND_RIGHTS,
            std::ptr::null_mut(),
        )
    };
    if copy_status == ERR_AUTHORIZATION_CANCELED {
        // SAFETY: `auth` came from `AuthorizationCreate` and is freed exactly once on this path.
        unsafe { AuthorizationFree(auth, FLAG_DEFAULTS) };
        return Err(ElevateError::Cancelled);
    }
    if copy_status != 0 {
        // SAFETY: `auth` came from `AuthorizationCreate` and is freed exactly once on this path.
        unsafe { AuthorizationFree(auth, FLAG_DEFAULTS) };
        return Err(ElevateError::Denied(status_message(
            "AuthorizationCopyRights",
            copy_status,
        )));
    }

    // Execute the tool as root. The prompt is normally already settled by
    // CopyRights; a second prompt here would also surface as Cancelled.
    let mut pipe: *mut libc::FILE = std::ptr::null_mut();
    // SAFETY: `auth` is live, `tool_c` is NUL-terminated, and `pipe` is one writable slot.
    let exec_status = unsafe {
        AuthorizationExecuteWithPrivileges(
            auth,
            tool_c.as_ptr(),
            FLAG_DEFAULTS,
            argv.as_ptr() as *mut *mut c_char,
            &mut pipe,
        )
    };
    // SAFETY: `auth` came from `AuthorizationCreate` and is freed exactly once here.
    unsafe { AuthorizationFree(auth, FLAG_DEFAULTS) };
    if exec_status == ERR_AUTHORIZATION_CANCELED {
        return Err(ElevateError::Cancelled);
    }
    if exec_status != 0 {
        return Err(ElevateError::LaunchFailed(status_message(
            "AuthorizationExecuteWithPrivileges",
            exec_status,
        )));
    }
    if pipe.is_null() {
        return Err(ElevateError::LaunchFailed(
            "AuthorizationExecuteWithPrivileges returned no output pipe".to_string(),
        ));
    }

    let tool_comm = tool_comm_name(tool);
    Ok(ElevateOutcome {
        output: read_output(pipe, tool_comm.as_deref())?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_builder_is_null_terminated_and_ordered() {
        let owned: Vec<CString> = ["install", "/a b/c", "501"]
            .iter()
            .map(|s| CString::new(*s).expect("cstring"))
            .collect();
        let raw = argv_pointers(&owned);
        assert_eq!(owned.len(), 3);
        assert_eq!(raw.len(), 4);
        assert!(raw[3].is_null());
        for (c, r) in owned.iter().zip(raw.iter()) {
            assert_eq!(c.as_ptr() as *mut c_char, *r);
        }
    }

    #[test]
    fn status_message_distinguishes_cancel() {
        assert!(status_message("copy", ERR_AUTHORIZATION_CANCELED).contains("canceled"));
        assert!(!status_message("copy", 0).contains("canceled"));
        assert!(status_message("exec", 1).contains("OSStatus 1"));
    }

    #[test]
    fn error_code_constants_match_darwin_headers() {
        assert_eq!(ERR_AUTHORIZATION_CANCELED, -60006);
    }

    #[test]
    fn reap_trampoline_finds_and_reaps_zombie_child_without_waitpid_any() {
        let mut child = std::process::Command::new("/usr/bin/true")
            .spawn()
            .expect("spawn true");
        let pid = child.id() as libc::pid_t;
        // Wait briefly until the child becomes a zombie.
        let mut saw_target = false;
        for _ in 0..25 {
            if direct_trampoline_child_pids(Some("true")).contains(&pid) {
                saw_target = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            saw_target,
            "direct_trampoline_child_pids must find zombie child pid {pid}"
        );
        reap_trampoline(Some("true"));
        assert!(
            !direct_trampoline_child_pids(Some("true")).contains(&pid),
            "reap_trampoline must reap zombie child pid {pid}"
        );
        // `waitpid` on the already-reaped pid returns ECHILD; `Child::try_wait` sees an error.
        let _ = child.try_wait();
    }
}
