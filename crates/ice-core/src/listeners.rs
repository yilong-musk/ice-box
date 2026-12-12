// SPDX-License-Identifier: GPL-3.0-or-later

//! Who is listening on a TCP port, and how to stop one of them.
//!
//! Used when a core restart cannot bind because the previous listener is
//! still there. The caller decides whether that process is this install's
//! sing-box.

use std::io;
#[cfg(target_os = "macos")]
use std::process::Command;
#[cfg(unix)]
use std::thread;
#[cfg(unix)]
use std::time::{Duration, Instant};

/// One process with a TCP listener on the queried port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenOwner {
    pub pid: u32,
    /// Executable path when the platform can resolve it, otherwise the
    /// process name.
    pub image: String,
}

/// Processes listening on `port` (every local address). Empty when the port
/// has no listener the current user can see.
pub fn tcp_listen_owners(port: u16) -> Vec<ListenOwner> {
    #[cfg(target_os = "macos")]
    {
        macos_listen_owners(port)
    }
    #[cfg(target_os = "linux")]
    {
        linux_listen_owners(port)
    }
    #[cfg(windows)]
    {
        windows_listen_owners(port)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = port;
        Vec::new()
    }
}

/// Stop `pid` when its image is still `image`. A reused pid is left alone.
/// `PermissionDenied` means another user owns it (the elevated core).
pub fn stop_listen_owner(pid: u32, image: &str) -> io::Result<()> {
    if pid == 0 || pid == std::process::id() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to signal this process",
        ));
    }
    let Some(current) = crate::process_image_path(pid) else {
        return Ok(());
    };
    if current != image {
        return Ok(());
    }
    #[cfg(unix)]
    {
        signal_pid(pid, libc::SIGTERM)?;
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if !pid_alive(pid) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(50));
        }
        signal_pid(pid, libc::SIGKILL)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        windows_terminate(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "stopping a listener requires a unix or windows host",
        ))
    }
}

#[cfg(unix)]
fn signal_pid(pid: u32, sig: i32) -> io::Result<()> {
    // SAFETY: `kill` takes a pid and a signal only.
    let rc = unsafe { libc::kill(pid as i32, sig) };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else if err.raw_os_error() == Some(libc::EPERM) {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("pid {pid} is owned by another user"),
        ))
    } else {
        Err(err)
    }
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    // SAFETY: `kill(pid, 0)` only probes for existence.
    let rc = unsafe { libc::kill(pid as i32, 0) };
    if rc == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(target_os = "macos")]
fn macos_listen_owners(port: u16) -> Vec<ListenOwner> {
    let output = Command::new("/usr/sbin/lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-F", "pc"])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    // lsof exits 1 when nothing matches. Any stdout is still the field list.
    let text = String::from_utf8_lossy(&output.stdout);
    let mut owners = Vec::new();
    for (pid, name) in parse_lsof_pc(&text) {
        let image = crate::process_image_path(pid).unwrap_or(name);
        push_owner(&mut owners, ListenOwner { pid, image });
    }
    owners
}

/// `lsof -F pc` records: a `p<pid>` line, then a `c<command>` line.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_lsof_pc(text: &str) -> Vec<(u32, String)> {
    let mut pid = None;
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.get(1..) else {
            continue;
        };
        match line.as_bytes().first().copied() {
            Some(b'p') => pid = rest.parse().ok(),
            Some(b'c') => {
                if let Some(pid) = pid {
                    out.push((pid, rest.to_string()));
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn linux_listen_owners(port: u16) -> Vec<ListenOwner> {
    let mut inodes = Vec::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(text) = std::fs::read_to_string(path) {
            inodes.extend(parse_proc_net_listeners(&text, port));
        }
    }
    if inodes.is_empty() {
        return Vec::new();
    }
    let mut owners = Vec::new();
    let Ok(proc) = std::fs::read_dir("/proc") else {
        return owners;
    };
    for entry in proc.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        let mut matched = false;
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let text = target.to_string_lossy();
            let Some(inode) = text
                .strip_prefix("socket:[")
                .and_then(|rest| rest.strip_suffix(']'))
                .and_then(|raw| raw.parse::<u64>().ok())
            else {
                continue;
            };
            if inodes.contains(&inode) {
                matched = true;
                break;
            }
        }
        if matched {
            let image = std::fs::read_link(format!("/proc/{pid}/exe"))
                .ok()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|| "unknown".to_string());
            push_owner(&mut owners, ListenOwner { pid, image });
        }
    }
    owners
}

/// Inodes of TCP listeners on `port` from `/proc/net/tcp` or `tcp6`.
#[cfg(target_os = "linux")]
fn parse_proc_net_listeners(text: &str, port: u16) -> Vec<u64> {
    let suffix = format!(":{port:04X}");
    let mut inodes = Vec::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 || cols[3] != "0A" || !cols[1].ends_with(&suffix) {
            continue;
        }
        if let Ok(inode) = cols[9].parse() {
            inodes.push(inode);
        }
    }
    inodes
}

#[cfg(windows)]
fn windows_listen_owners(port: u16) -> Vec<ListenOwner> {
    let mut owners = Vec::new();
    // AF_INET = 2, AF_INET6 = 23. Avoid pulling in the WinSock feature for two constants.
    windows_table(&mut owners, port, 2, false);
    windows_table(&mut owners, port, 23, true);
    owners
}

#[cfg(windows)]
fn windows_table(owners: &mut Vec<ListenOwner>, port: u16, family: u32, v6: bool) {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };

    let mut size = 0u32;
    // SAFETY: a null table with a size pointer asks for the required length.
    let probe = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            family,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    // ERROR_INSUFFICIENT_BUFFER = 122. NO_ERROR with size 0 means an empty table.
    if probe != 122 || size == 0 {
        return;
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: `buf` is `size` bytes and is only read after a successful call.
    let status = unsafe {
        GetExtendedTcpTable(
            buf.as_mut_ptr().cast(),
            &mut size,
            0,
            family,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if status != 0 || (size as usize) > buf.len() {
        return;
    }
    if v6 {
        read_rows::<MIB_TCP6TABLE_OWNER_PID, MIB_TCP6ROW_OWNER_PID>(
            &buf[..size as usize],
            port,
            owners,
            |row| row.dwLocalPort,
            |row| row.dwOwningPid,
        );
    } else {
        read_rows::<MIB_TCPTABLE_OWNER_PID, MIB_TCPROW_OWNER_PID>(
            &buf[..size as usize],
            port,
            owners,
            |row| row.dwLocalPort,
            |row| row.dwOwningPid,
        );
    }
}

#[cfg(windows)]
fn read_rows<Table, Row>(
    buf: &[u8],
    port: u16,
    owners: &mut Vec<ListenOwner>,
    local_port: impl Fn(&Row) -> u32,
    pid_of: impl Fn(&Row) -> u32,
) {
    if buf.len() < std::mem::size_of::<u32>() {
        return;
    }
    let count = u32::from_ne_bytes(buf[..4].try_into().unwrap_or([0; 4])) as usize;
    let row_size = std::mem::size_of::<Row>();
    let start = std::mem::size_of::<Table>() - row_size;
    for index in 0..count {
        let offset = start + index * row_size;
        let Some(bytes) = buf.get(offset..offset + row_size) else {
            break;
        };
        // SAFETY: `bytes` is exactly one `Row`. The API buffer is not guaranteed
        // to be aligned, so the copy is unaligned. `Row` is a plain Windows struct.
        let row = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<Row>()) };
        let found = u16::from_be(local_port(&row) as u16);
        if found != port {
            continue;
        }
        let pid = pid_of(&row);
        if pid == 0 {
            continue;
        }
        let image = crate::process_image_path(pid).unwrap_or_else(|| "unknown".to_string());
        push_owner(owners, ListenOwner { pid, image });
    }
}

#[cfg(windows)]
fn windows_terminate(pid: u32) -> io::Result<()> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

    // SAFETY: terminate-only access; a null handle is checked before use and closed once.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return match io::Error::last_os_error().raw_os_error() {
                Some(err) if err == ERROR_INVALID_PARAMETER as i32 => Ok(()),
                Some(err) if err == ERROR_ACCESS_DENIED as i32 => Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("pid {pid} is owned by another token"),
                )),
                _ => Err(io::Error::last_os_error()),
            };
        }
        let ok = TerminateProcess(handle, 1);
        CloseHandle(handle);
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

fn push_owner(owners: &mut Vec<ListenOwner>, owner: ListenOwner) {
    if !owners.iter().any(|existing| existing.pid == owner.pid) {
        owners.push(owner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsof_field_list_pairs_pid_with_command() {
        let parsed = parse_lsof_pc("p4248\ncsing-box\np7\n");
        assert_eq!(parsed, vec![(4248, "sing-box".to_string())]);
    }

    #[test]
    fn listen_owners_see_this_process() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let owners = tcp_listen_owners(port);
        assert!(
            owners.iter().any(|owner| owner.pid == std::process::id()),
            "owners of {port}: {owners:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_net_listener_inode_matches_port() {
        let text = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             0: 00000000:45E2 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 99 1 0000000000000000 100 0 0 10 0\n\
             1: 0100007F:0050 00000000:0000 01 00000000:00000000 00:00000000 00000000     0        0 5 1 0000000000000000 100 0 0 10 0\n";
        assert_eq!(parse_proc_net_listeners(text, 0x45E2), vec![99]);
        assert!(parse_proc_net_listeners(text, 80).is_empty());
    }
}
