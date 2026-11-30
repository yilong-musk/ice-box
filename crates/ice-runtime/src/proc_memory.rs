// SPDX-License-Identifier: GPL-3.0-or-later

//! Per-process memory figure, for the Home memory readout.
//!
//! Scope: the core process (sing-box) and the app's own main process only.
//! WebView helpers and the privileged helper daemon are out of scope, so the
//! figure is lower than the whole-app number in Activity Monitor / Task
//! Manager. macOS reads the physical footprint, Windows the private working
//! set; the metric choice and its limits are documented in
//! `docs/architecture.md` ("Runtime reads and diagnostics").
//!
//! macOS degradation: a privileged core (helper / TUN) runs as root and its
//! memory cannot be read from the unprivileged app, so the caller falls back to
//! the app-only figure — never elevated just to read it.

use std::io;

use serde::Serialize;

/// Where the Home memory readout turns yellow and red, in whole MB.
///
/// The bands travel with the figure because they depend on how it was
/// measured: the UI must not guess the platform to pick them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct MemoryBands {
    /// The readout is yellow from this value up.
    pub warn_mb: u32,
    /// The readout is red from this value up.
    pub bad_mb: u32,
}

/// Baseline bands: below 60 MB green, 60–99 yellow, 100 and above red.
const BASE_BANDS: MemoryBands = MemoryBands {
    warn_mb: 60,
    bad_mb: 100,
};

/// macOS starts both bands this much higher. Its app figure is the physical
/// footprint of a process that also hosts AppKit and the WebKit UI side, which
/// idles around 50 MB where the Windows private working set idles around 15.
#[cfg(any(target_os = "macos", test))]
const MACOS_BAND_SHIFT_MB: u32 = 20;

/// Bands for the figure [`process_memory_bytes`] reports on this platform.
#[cfg(target_os = "macos")]
pub const MEMORY_BANDS: MemoryBands = MemoryBands {
    warn_mb: BASE_BANDS.warn_mb + MACOS_BAND_SHIFT_MB,
    bad_mb: BASE_BANDS.bad_mb + MACOS_BAND_SHIFT_MB,
};

/// Bands for the figure [`process_memory_bytes`] reports on this platform.
#[cfg(not(target_os = "macos"))]
pub const MEMORY_BANDS: MemoryBands = BASE_BANDS;

// The yellow band must start below the red one on every platform.
const _: () = assert!(MEMORY_BANDS.warn_mb < MEMORY_BANDS.bad_mb);

/// Memory footprint of `pid` in bytes.
///
/// Errors are expected (process gone, no permission): callers treat them as
/// "unreadable" and degrade the readout instead of inventing a number.
#[cfg(target_os = "macos")]
pub fn process_memory_bytes(pid: u32) -> io::Result<u64> {
    // SAFETY: `rusage_info_v4` is plain integers; all-zero is valid before the kernel fills it.
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: `&mut info` is one writable struct of the size the API expects.
    let rc = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V4,
            &mut info as *mut libc::rusage_info_v4 as *mut libc::rusage_info_t,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.ri_phys_footprint)
}

/// Windows: the private working set — the process's own resident pages — with
/// the total working set as the fallback on builds that predate the counter
/// (Windows 10 22H2 / Windows 11 22H2, September 2023 cumulative update).
#[cfg(windows)]
pub fn process_memory_bytes(pid: u32) -> io::Result<u64> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // SAFETY: query-only access to a process id; a null handle is handled next.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `PROCESS_MEMORY_COUNTERS_EX2` is plain integers and `cb` is set before the call.
    let mut counters: PROCESS_MEMORY_COUNTERS_EX2 = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
    // SAFETY: `counters` is one writable struct whose `cb` describes its size.
    let ok = unsafe {
        GetProcessMemoryInfo(
            handle,
            &mut counters as *mut PROCESS_MEMORY_COUNTERS_EX2 as *mut PROCESS_MEMORY_COUNTERS,
            counters.cb,
        )
    };
    if ok != 0 && counters.PrivateWorkingSetSize > 0 {
        // SAFETY: the handle came from `OpenProcess` and is closed exactly once.
        unsafe { CloseHandle(handle) };
        return Ok(counters.PrivateWorkingSetSize as u64);
    }
    // SAFETY: `PROCESS_MEMORY_COUNTERS` is plain integers and `cb` is set before the call.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: `counters` is one writable struct whose `cb` describes its size.
    let ok = unsafe { GetProcessMemoryInfo(handle, &mut counters, counters.cb) };
    // SAFETY: the handle came from `OpenProcess` and is closed exactly once.
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(counters.WorkingSetSize as u64)
}

/// Linux / other Unix: `VmRSS` from procfs. Exercised by the local gate; the
/// shipped desktop targets are macOS and Windows.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn process_memory_bytes(pid: u32) -> io::Result<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status"))?;
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("VmRSS:") else {
            continue;
        };
        let kb: u64 = rest
            .split_whitespace()
            .next()
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "VmRSS is not a number"))?;
        return Ok(kb.saturating_mul(1024));
    }
    Err(io::Error::new(io::ErrorKind::NotFound, "VmRSS missing"))
}

#[cfg(not(any(unix, windows)))]
pub fn process_memory_bytes(pid: u32) -> io::Result<u64> {
    let _ = pid;
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process memory is not available on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_are_the_baseline_shifted_up_on_macos() {
        assert_eq!((BASE_BANDS.warn_mb, BASE_BANDS.bad_mb), (60, 100));
        let shift = if cfg!(target_os = "macos") {
            MACOS_BAND_SHIFT_MB
        } else {
            0
        };
        assert_eq!(MEMORY_BANDS.warn_mb, BASE_BANDS.warn_mb + shift);
        assert_eq!(MEMORY_BANDS.bad_mb, BASE_BANDS.bad_mb + shift);
    }

    #[test]
    fn own_process_memory_is_readable() {
        let bytes = process_memory_bytes(std::process::id()).expect("own memory must be readable");
        assert!(bytes > 0, "own memory must be positive, got {bytes}");
    }

    /// The Home row reads the core through the same cross-process path.
    #[cfg(unix)]
    #[test]
    fn same_user_child_process_memory_is_readable() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn a child process");
        // spawn() can return before the loader faults in the child's pages.
        // Bound the wait and always reap the child, including assertion failures.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let result = loop {
            let result = process_memory_bytes(child.id());
            if !matches!(result, Ok(0)) || std::time::Instant::now() >= deadline {
                break result;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let _ = child.kill();
        let _ = child.wait();
        let bytes = result.expect("child memory must be readable");
        assert!(bytes > 0, "child memory must be positive, got {bytes}");
    }

    #[test]
    fn unreadable_pid_reports_an_error_instead_of_a_number() {
        // Never a live process: Linux has no procfs entry, macOS / Windows
        // refuse the query. Callers must degrade, not invent a figure.
        assert!(process_memory_bytes(u32::MAX).is_err());
    }
}
