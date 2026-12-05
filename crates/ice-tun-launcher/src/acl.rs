// SPDX-License-Identifier: GPL-3.0-or-later

//! Take ownership, reset DACLs, and copy files into admin-owned trees.
//! Directories are wiped before recreate so a pre-created ProgramData owner
//! cannot keep WRITE_DAC across `std::fs::copy`.

use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

pub use ice_tun_pin::ProtectedUsersAccess as UsersAccess;

pub fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

fn unlink_reparse_point(path: &Path) -> Result<(), ()> {
    std::fs::remove_dir(path)
        .or_else(|_| std::fs::remove_file(path))
        .map_err(|_| ())
}

fn create_dir_admin_only(path: &Path) -> Result<(), ()> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;

    const ADMIN_ONLY_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
    let sddl_wide: Vec<u16> = ADMIN_ONLY_SDDL
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `sddl_wide` is NUL-terminated and `sd` receives a LocalAlloc descriptor freed below.
    let parsed = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_wide.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    };
    if parsed == 0 || sd.is_null() {
        return Err(());
    }
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    let path_wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `path_wide` is NUL-terminated and `attrs.lpSecurityDescriptor` stays valid until `LocalFree`.
    // `CreateDirectoryW` fails if `path` was raced/squatted between wipe and create.
    let created = unsafe { CreateDirectoryW(path_wide.as_ptr(), &attrs) };
    // SAFETY: `sd` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
    unsafe {
        let _ = LocalFree(sd as _);
    }
    if created == 0 {
        return Err(());
    }
    Ok(())
}

pub fn wipe_and_create_dir(path: &Path, users: UsersAccess) -> Result<(), ()> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if is_reparse_point(&meta) {
            unlink_reparse_point(path)?;
        } else {
            let _ = take_ownership(path);
            // Recursive grant is only to make a pre-existing tree deletable.
            // The tree that sing-box later reads is locked by [`apply_acl`].
            let _ = icacls(
                path,
                &[
                    "/grant:r".to_string(),
                    format!("{}:(OI)(CI)F", ice_tun_pin::SID_ADMINISTRATORS),
                    "/T".to_string(),
                    "/C".to_string(),
                ],
            );
            std::fs::remove_dir_all(path).map_err(|_| ())?;
        }
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent).map_err(|_| ())?;
        }
    }
    create_dir_admin_only(path)?;
    let meta = std::fs::symlink_metadata(path).map_err(|_| ())?;
    if is_reparse_point(&meta) || !meta.is_dir() {
        return Err(());
    }
    apply_acl(path, true, users)?;
    set_owner_administrators(path, true)
}

pub fn copy_protected_file(src: &Path, dest: &Path, users: UsersAccess) -> Result<(), ()> {
    if let Ok(meta) = std::fs::symlink_metadata(dest) {
        if is_reparse_point(&meta) {
            unlink_reparse_point(dest)?;
        } else {
            let _ = std::fs::remove_file(dest);
        }
    }
    std::fs::copy(src, dest).map_err(|_| ())?;
    apply_acl(dest, false, users)?;
    set_owner_administrators(dest, false)
}

/// Lock `path` to SYSTEM + Administrators (and optional Users).
///
/// Directory grants are inheritable `(OI)(CI)` so *new* children pick them up.
/// Existing files are then locked with a **file** DACL (`SYSTEM:F` /
/// `Administrators:F`, no inherit flags). Do not run `icacls /T` with
/// `(OI)(CI)`: that combination strips file DACLs and leaves staged
/// `.srs` copies unreadable by the elevated core on the next TUN start.
pub fn apply_acl(path: &Path, directory: bool, users: UsersAccess) -> Result<(), ()> {
    apply_acl_object(path, directory, users)?;
    if directory {
        apply_acl_children(path, users)?;
    }
    Ok(())
}

fn apply_acl_object(path: &Path, directory: bool, users: UsersAccess) -> Result<(), ()> {
    icacls(path, &ice_tun_pin::icacls_reset_inheritance_args())?;
    icacls(
        path,
        &ice_tun_pin::icacls_grant_protected_args(directory, users),
    )
}

fn apply_acl_children(dir: &Path, users: UsersAccess) -> Result<(), ()> {
    let dir_meta = std::fs::symlink_metadata(dir).map_err(|_| ())?;
    if is_reparse_point(&dir_meta) || !dir_meta.is_dir() {
        return Err(());
    }
    let entries = std::fs::read_dir(dir).map_err(|_| ())?;
    for entry in entries {
        let entry = entry.map_err(|_| ())?;
        let child = entry.path();
        let meta = std::fs::symlink_metadata(&child).map_err(|_| ())?;
        if is_reparse_point(&meta) {
            return Err(());
        }
        if meta.is_dir() {
            apply_acl(&child, true, users)?;
        } else {
            apply_acl_object(&child, false, users)?;
        }
    }
    Ok(())
}

pub fn take_ownership(path: &Path) -> Result<(), ()> {
    let mut cmd = Command::new(ice_tun_pin::system32_tool("takeown.exe"));
    cmd.args(["/F"])
        .arg(path)
        .args(["/A", "/R", "/SKIPSL", "/D", "Y"]);
    match cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
    {
        Ok(status) if status.success() => Ok(()),
        _ => Err(()),
    }
}

pub fn set_owner_administrators(path: &Path, recursive: bool) -> Result<(), ()> {
    let mut extra = vec![
        "/setowner".to_string(),
        ice_tun_pin::SID_ADMINISTRATORS.to_string(),
    ];
    if recursive {
        extra.push("/T".to_string());
        extra.push("/C".to_string());
    }
    icacls(path, &extra)
}

pub fn remove_protected_tree(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if is_reparse_point(&meta) {
        let _ = unlink_reparse_point(path);
        return;
    }
    let _ = take_ownership(path);
    let _ = icacls(
        path,
        &[
            "/grant:r".to_string(),
            format!("{}:(OI)(CI)F", ice_tun_pin::SID_ADMINISTRATORS),
            "/T".to_string(),
            "/C".to_string(),
        ],
    );
    let _ = std::fs::remove_dir_all(path);
}

fn icacls(path: &Path, extra: &[String]) -> Result<(), ()> {
    let mut cmd = Command::new(ice_tun_pin::system32_tool("icacls.exe"));
    cmd.arg(path).args(extra).arg("/L");
    match cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
    {
        Ok(status) if status.success() => Ok(()),
        _ => Err(()),
    }
}
