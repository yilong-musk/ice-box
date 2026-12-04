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

fn direct_trampoline_child_pids() -> Vec<libc::pid_t> {
    // SAFETY: `getpid` has no arguments and no failure mode.
    let self_pid = unsafe { libc::getpid() };
    let mut pids = vec![0 as libc::pid_t; 64];
    let buf_bytes = (pids.len() * std::mem::size_of::<libc::pid_t>()) as c_int;
    // SAFETY: `pids` is writable for `buf_bytes` bytes; `proc_listchildpids` returns byte count.
    let bytes = unsafe { proc_listchildpids(self_pid, pids.as_mut_ptr().cast(), buf_bytes) };
    if bytes <= 0 {
        return Vec::new();
    }
    let count = (bytes as usize / std::mem::size_of::<libc::pid_t>()).min(pids.len());
    let mut matches = Vec::new();
    for &pid in &pids[..count] {
        if pid <= 0 {
            continue;
        }
        // SAFETY: `proc_bsdinfo` is a POD struct filled by `proc_pidinfo`.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as c_int;
        // SAFETY: `info` has size `size` bytes.
        let n = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        if n <= 0 {
            continue;
        }
        let comm_bytes: Vec<u8> = info
            .pbi_comm
            .iter()
            .take_while(|&&b| b != 0)
            .map(|&b| b as u8)
            .collect();
        let name_bytes: Vec<u8> = info
            .pbi_name
            .iter()
            .take_while(|&&b| b != 0)
            .map(|&b| b as u8)
            .collect();
        let comm = String::from_utf8_lossy(&comm_bytes);
        let name = String::from_utf8_lossy(&name_bytes);
        if comm.contains("authtr") || name.contains("authtrampoline") {
            matches.push(pid);
        }
    }
    matches
}

/// Reap only the AuthorizationServices trampoline child (never `waitpid(-1)`,
/// which would steal unrelated multi-threaded child exits like `sing-box`).
fn reap_trampoline() {
    for _ in 0..25 {
        let targets = direct_trampoline_child_pids();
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

fn read_output(pipe: *mut libc::FILE) -> Result<String, ElevateError> {
    // SAFETY: `pipe` is a valid `FILE*` owned by this function.
    let raw_fd = unsafe { libc::fileno(pipe) };
    let dup_fd = if raw_fd >= 0 {
        // SAFETY: `raw_fd` is open while `pipe` is live.
        unsafe { libc::dup(raw_fd) }
    } else {
        -1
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
        return Err(ElevateError::Io(format!(
            "dup authorization pipe: {}",
            std::io::Error::last_os_error()
        )));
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
    reap_trampoline();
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

    Ok(ElevateOutcome {
        output: read_output(pipe)?,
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
}
