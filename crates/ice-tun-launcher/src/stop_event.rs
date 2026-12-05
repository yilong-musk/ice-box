// SPDX-License-Identifier: GPL-3.0-or-later

//! Named stop event for the elevated TUN core.
//!
//! A file in a user-writable directory is an unauthenticated kill switch and
//! a junction LPE primitive. This event lives in the Global namespace with a
//! DACL (SYSTEM + Administrators full; interactive user modify) and a Medium
//! integrity label so the unelevated app can `SetEvent`.

use std::os::windows::ffi::OsStrExt;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ALREADY_EXISTS, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenEventW, OpenProcessToken, ResetEvent, SetEvent,
    WaitForSingleObject, EVENT_MODIFY_STATE,
};

pub struct StopEvent {
    handle: HANDLE,
}

impl StopEvent {
    pub fn create() -> Result<Self, String> {
        let sid =
            current_user_sid_string().ok_or_else(|| "resolve current user SID".to_string())?;
        let sddl = format!(
            "O:BAD:P(A;;0x1F0003;;;SY)(A;;0x1F0003;;;BA)(A;;0x00100002;;;{sid})S:(ML;;NW;;;ME)"
        );
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let wide = wide_z(&sddl);
        // SAFETY: `wide` is NUL-terminated and `sd` is one writable descriptor slot.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            return Err("build stop-event security descriptor".to_string());
        }
        let attrs = windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>()
                as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let event_name = ice_tun_pin::tun_stop_event_name_for_sid(&sid);
        let name = wide_z(&event_name);

        // Retry briefly if a previous launcher handle is still closing; refuse
        // a persistently pre-existing event whose DACL we did not create.
        let mut created: Option<HANDLE> = None;
        for attempt in 0..5 {
            // SAFETY: `sd` is valid until `LocalFree` after this loop, and `name` is NUL-terminated.
            let handle = unsafe { CreateEventW(&attrs, 1, 0, name.as_ptr()) };
            // SAFETY: `GetLastError` reads only thread-local state immediately after `CreateEventW`.
            let err = unsafe { GetLastError() };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                // SAFETY: `sd` came from `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
                unsafe {
                    let _ = LocalFree(sd as _);
                }
                return Err(format!("CreateEventW({event_name}) failed (error {err})"));
            }
            if err == ERROR_ALREADY_EXISTS {
                // SAFETY: `handle` is valid and closed before retrying or failing closed.
                unsafe {
                    let _ = CloseHandle(handle);
                }
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                // SAFETY: `sd` came from `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
                unsafe {
                    let _ = LocalFree(sd as _);
                }
                return Err(format!(
                    "stop event {event_name} already exists; refusing to reuse an unverified event"
                ));
            }
            created = Some(handle);
            break;
        }
        // SAFETY: `sd` came from the conversion above and is freed exactly once.
        unsafe {
            let _ = LocalFree(sd as _);
        }
        let handle = created.ok_or_else(|| format!("create stop event {event_name}"))?;
        // SAFETY: `handle` is a live event handle owned by `self`.
        let reset_ok = unsafe { ResetEvent(handle) };
        if reset_ok == 0 {
            // SAFETY: `handle` is valid and closed on error.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(format!("ResetEvent({event_name}) failed"));
        }
        Ok(Self { handle })
    }

    /// True when the unelevated app requested a graceful stop.
    pub fn wait_signaled(&self, timeout_ms: u32) -> bool {
        // SAFETY: `self.handle` is a live event handle owned by `self`.
        unsafe { WaitForSingleObject(self.handle, timeout_ms) == WAIT_OBJECT_0 }
    }
}

/// Best-effort graceful stop signal for `--delete-task` (tries the per-user
/// event first, then the legacy global name).
pub fn signal_existing_stop_event() {
    let mut names = Vec::new();
    if let Some(sid) = current_user_sid_string() {
        names.push(ice_tun_pin::tun_stop_event_name_for_sid(&sid));
    }
    names.push(ice_tun_pin::TUN_STOP_EVENT_NAME.to_string());
    for event_name in names {
        let wide = wide_z(&event_name);
        // SAFETY: `wide` is NUL-terminated.
        let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, wide.as_ptr()) };
        if !handle.is_null() {
            // SAFETY: `handle` is live and non-null.
            unsafe {
                let _ = SetEvent(handle);
                let _ = CloseHandle(handle);
            }
        }
    }
}

impl Drop for StopEvent {
    fn drop(&mut self) {
        if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
            // SAFETY: `self.handle` is live and non-null, and this is the only close for it.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

fn current_user_sid_string() -> Option<String> {
    // SAFETY: each handle is opened and closed inside this block, and `TOKEN_USER` lives in `buf`.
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
        let slice = std::slice::from_raw_parts(sid_str, len);
        let value = String::from_utf16_lossy(slice);
        let _ = LocalFree(sid_str as _);
        Some(value)
    }
}

fn wide_z(value: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(Some(0)).collect()
}
