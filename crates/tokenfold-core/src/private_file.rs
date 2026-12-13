//! Owner-only files shared by the proxy and its local receipt inspector.

use std::fs::File;
use std::io;
use std::path::Path;

fn unsafe_file() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "not an owner-only regular file",
    )
}

/// Open only an owner-only, unlinked regular file. The parent directory is operator-controlled.
pub fn open(path: &Path) -> io::Result<File> {
    open_impl(path, OpenMode::OrCreate)
}

/// Verify ownership and identity without creating the file or granting write access.
pub fn open_readonly(path: &Path) -> io::Result<File> {
    open_impl(path, OpenMode::ReadOnly)
}

pub fn open_existing(path: &Path) -> io::Result<File> {
    open_impl(path, OpenMode::Existing)
}

pub fn create_new(path: &Path) -> io::Result<File> {
    open_impl(path, OpenMode::New)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn publish_new(staging: &Path, target: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, staging, CWD, target, RenameFlags::NOREPLACE).map_err(io::Error::from)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn publish_new(staging: &Path, target: &Path) -> io::Result<()> {
    std::fs::hard_link(staging, target)?;
    std::fs::remove_file(staging)
}

enum OpenMode {
    ReadOnly,
    Existing,
    OrCreate,
    New,
}

#[cfg(unix)]
pub fn effective_uid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid takes no arguments and has no memory preconditions.
    unsafe { geteuid() }
}

#[cfg(unix)]
fn open_impl(path: &Path, mode: OpenMode) -> io::Result<File> {
    use std::fs::{self, Metadata, OpenOptions};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let owner = effective_uid();
    let verify = |meta: &Metadata| {
        if meta.is_file() && meta.uid() == owner && meta.mode() & 0o077 == 0 && meta.nlink() == 1 {
            Ok(())
        } else {
            Err(unsafe_file())
        }
    };
    match fs::symlink_metadata(path) {
        Ok(meta) => verify(&meta)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    let mut options = OpenOptions::new();
    if matches!(mode, OpenMode::ReadOnly) {
        use rustix::fs::OFlags;
        // A swapped FIFO or symlink must not block the reader or redirect the open.
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    let file = options
        .read(true)
        .write(!matches!(mode, OpenMode::ReadOnly))
        .create(matches!(mode, OpenMode::OrCreate))
        .create_new(matches!(mode, OpenMode::New))
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    let actual = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    verify(&actual)?;
    verify(&named)?;
    if (actual.dev(), actual.ino()) != (named.dev(), named.ino()) {
        return Err(unsafe_file());
    }
    #[cfg(target_os = "macos")]
    verify_no_extended_acl(&file)?;
    Ok(file)
}

#[cfg(target_os = "macos")]
pub fn verify_no_extended_acl(file: &File) -> io::Result<()> {
    use std::{ffi::c_void, os::fd::AsRawFd};
    unsafe extern "C" {
        fn acl_get_fd(fd: i32) -> *mut c_void;
        fn acl_free(acl: *mut c_void) -> i32;
    }
    // SAFETY: file owns this live descriptor. On Darwin ENOENT means there is no extended ACL.
    let acl = unsafe { acl_get_fd(file.as_raw_fd()) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(error)
        };
    }
    // SAFETY: acl_get_fd transferred this ACL. Reject any extended ACL even if its entries deny access.
    unsafe { acl_free(acl) };
    Err(unsafe_file())
}

#[cfg(windows)]
use windows::open_impl;
#[cfg(windows)]
pub(crate) use windows::verify_single_file;

#[cfg(windows)]
pub use windows::publish_new;

#[cfg(windows)]
mod windows {
    use super::{File, OpenMode, Path, io, unsafe_file};
    use std::ffi::c_void;
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{
        GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
        ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
        SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID,
        SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileInformationByHandle, MoveFileExW, OPEN_ALWAYS, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // Protected DACL; grant full access only to the file's owner rights SID.
    const OWNER_DACL: &str = "D:P(A;;FA;;;OW)";

    fn name(path: &Path) -> io::Result<Vec<u16>> {
        let mut name: Vec<_> = path.as_os_str().encode_wide().collect();
        if name.contains(&0) {
            return Err(unsafe_file());
        }
        name.push(0);
        Ok(name)
    }

    pub fn publish_new(staging: &Path, target: &Path) -> io::Result<()> {
        let (staging, target) = (name(staging)?, name(target)?);
        // SAFETY: both paths are terminated and live. Zero flags prohibit replacing a target.
        if unsafe { MoveFileExW(staging.as_ptr(), target.as_ptr(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    struct Allocation(*mut c_void);

    impl Drop for Allocation {
        fn drop(&mut self) {
            // SAFETY: only successful Win32 LocalAlloc-returning calls set the pointer.
            if !self.0.is_null() {
                unsafe { LocalFree(self.0) };
            }
        }
    }

    fn token_user() -> io::Result<Vec<usize>> {
        let mut token = null_mut();
        // SAFETY: GetCurrentProcess returns the current process pseudo-handle and token is writable.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: OpenProcessToken transferred ownership of the live token handle.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut len = 0u32;
        // SAFETY: a zero-sized null buffer queries the required size without writing through it.
        unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut len) };
        if (len as usize) < size_of::<TOKEN_USER>() {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
        // SAFETY: storage is word-aligned and contains at least len writable bytes.
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                storage.as_mut_ptr().cast(),
                len,
                &mut len,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(storage)
    }

    pub(super) fn open_impl(path: &Path, mode: OpenMode) -> io::Result<File> {
        if path
            .file_name()
            .is_none_or(|name| name.encode_wide().any(|c| c == u16::from(b':')))
        {
            return Err(unsafe_file());
        }
        let name = name(path)?;
        let user = token_user()?;
        // SAFETY: token_user returned a populated TOKEN_USER with its SID inside the live buffer.
        let owner = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        let mut sid_text = null_mut();
        // SAFETY: owner is the current token's valid SID and sid_text is writable.
        if unsafe { ConvertSidToStringSidW(owner, &mut sid_text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _sid = Allocation(sid_text.cast());
        let mut len = 0;
        // SAFETY: the successful call returned a NUL-terminated UTF-16 SID string.
        let sid = unsafe {
            while *sid_text.add(len) != 0 {
                len += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(sid_text, len))
        };
        let sddl: Vec<_> = format!("O:{sid}{OWNER_DACL}")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut descriptor = Allocation(null_mut());
        // SAFETY: the UTF-16 string is terminated, and the output pointer lives through the call.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor.0,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        // SAFETY: the terminated path and live security attributes remain valid during CreateFileW.
        let raw = unsafe {
            CreateFileW(
                name.as_ptr(),
                if matches!(mode, OpenMode::ReadOnly) {
                    GENERIC_READ
                } else {
                    GENERIC_READ | GENERIC_WRITE
                },
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attrs,
                match mode {
                    OpenMode::ReadOnly | OpenMode::Existing => OPEN_EXISTING,
                    OpenMode::OrCreate => OPEN_ALWAYS,
                    OpenMode::New => CREATE_NEW,
                },
                FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: ownership of the successful CreateFileW handle transfers to File.
        let file = unsafe { File::from_raw_handle(raw) };
        verify(&file, owner)?;
        Ok(file)
    }

    pub(crate) fn verify_single_file(file: &File) -> io::Result<()> {
        let raw = file.as_raw_handle();
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the file handle and the output struct are valid for this call.
        if unsafe { GetFileInformationByHandle(raw, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if !file.metadata()?.is_file()
            || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || info.nNumberOfLinks != 1
        {
            return Err(unsafe_file());
        }
        Ok(())
    }

    fn verify(file: &File, expected_owner: PSID) -> io::Result<()> {
        verify_single_file(file)?;
        let raw = file.as_raw_handle();
        let mut descriptor = Allocation(null_mut());
        let mut owner = null_mut();
        // SAFETY: the live handle provides its security descriptor and unused outputs are null.
        let status = unsafe {
            GetSecurityInfo(
                raw,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor.0,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        // SAFETY: both SIDs are backed by live buffers for this call.
        if owner.is_null() || unsafe { EqualSid(owner, expected_owner) } == 0 {
            return Err(unsafe_file());
        }
        let mut sddl = null_mut();
        let mut len = 0;
        // SAFETY: the descriptor is live and the outputs remain writable for this call.
        if unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor.0,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut sddl,
                &mut len,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let _allocation = Allocation(sddl.cast());
        // SAFETY: the successful Win32 call supplied len UTF-16 code units backed by _allocation.
        let rendered =
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(sddl, len as usize) });
        if rendered.trim_end_matches('\0') != OWNER_DACL {
            return Err(unsafe_file());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn readonly_verifies_owner_only_file_without_creating_or_modifying_it() {
        let path = std::env::temp_dir().join(format!(
            "tokenfold-private-{}",
            crate::stats::generate_request_id()
        ));
        assert_eq!(
            open_readonly(&path).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        create_new(&path).unwrap().write_all(b"original").unwrap();
        let mut reader = open_readonly(&path).unwrap();
        assert!(reader.write_all(b"changed").is_err());
        let mut content = String::new();
        reader.read_to_string(&mut content).unwrap();
        assert_eq!(content, "original");
        drop(reader);
        let alias = path.with_extension("link");
        std::fs::hard_link(&path, &alias).unwrap();
        assert!(open_readonly(&path).is_err());
        std::fs::remove_file(alias).unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
