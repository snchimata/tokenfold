use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::Instant;

use serde::Deserialize;
use serde_json::{Value, json};
use tokenfold_core::{CompressionInput, CompressionPolicy, Fidelity, InputFormat, TokenFoldError};

const MAX_BYTES: u64 = 256 * 1024;
const MAX_ROOTS: usize = 16;
const INVALID_PATH: &str = "path must be relative to a configured workspace root";
const UNAVAILABLE: &str = "workspace file is missing or not an approved regular file";

pub(super) struct WorkspaceRead(Vec<File>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    path: String,
    #[serde(default)]
    root: usize,
}

pub(super) fn descriptor() -> Value {
    json!({
        "name": "tokenfold_read",
        "description": "Read redacted UTF-8 text (up to 256 KiB) from a host-approved workspace directory and return a receipt.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "A root-relative path with / separators."},
                "root": {"type": "integer", "minimum": 0, "default": 0, "description": "Index of the host-configured root."},
            },
            "required": ["path"],
            "additionalProperties": false,
        },
        "annotations": {"readOnlyHint": true},
    })
}

impl WorkspaceRead {
    pub(super) fn load() -> Result<Option<Self>, TokenFoldError> {
        if std::env::var_os("TOKENFOLD_MCP_READ").as_deref() != Some(OsStr::new("1")) {
            return Ok(None);
        }
        let invalid_roots = || {
            TokenFoldError::ConfigError(
                "TOKENFOLD_MCP_READ_ROOTS must list 1–16 existing absolute workspace directories"
                    .into(),
            )
        };
        let roots = std::env::var_os("TOKENFOLD_MCP_READ_ROOTS").ok_or_else(invalid_roots)?;
        let mut handles = Vec::new();
        for root in std::env::split_paths(&roots) {
            if handles.len() == MAX_ROOTS || !root.is_absolute() {
                return Err(invalid_roots());
            }
            handles.push(platform::open_root(&root).map_err(|_| invalid_roots())?);
        }
        if handles.is_empty() {
            return Err(invalid_roots());
        }
        Ok(Some(Self(handles)))
    }

    pub(super) fn run(&self, arguments: Value) -> Result<Value, &'static str> {
        let args: ReadArgs =
            serde_json::from_value(arguments).map_err(|_| "invalid read arguments")?;
        let path = args.path.as_str();
        if path.len() > 4096
            || path.contains(['\\', ':'])
            || path.chars().any(char::is_control)
            || path.split('/').any(|part| {
                matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case("..namedfork")
            })
        {
            return Err(INVALID_PATH);
        }
        let root = self.0.get(args.root).ok_or(INVALID_PATH)?;
        let (file, size) = platform::open_file(root, path).map_err(|_| UNAVAILABLE)?;
        if size > MAX_BYTES {
            return Err("workspace file exceeds 256 KiB");
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| UNAVAILABLE)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err("workspace file exceeds 256 KiB");
        }
        if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
            return Err("workspace file is not UTF-8 text");
        }
        let policy = CompressionPolicy::builder()
            .fidelity(Fidelity::Lossless)
            .build()
            .map_err(|_| "workspace read policy is unavailable")?;
        let output = tokenfold_core::pipeline::provider_baseline(
            CompressionInput {
                format: InputFormat::PlainText,
                bytes,
            },
            &policy,
            Instant::now(),
        )
        .map_err(|_| "workspace file could not be safely redacted")?;
        let content = String::from_utf8(output.bytes)
            .map_err(|_| "workspace file could not be safely redacted")?;
        Ok(json!({"content": content, "report": output.report}))
    }
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
mod platform {
    use super::*;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    use rustix::fs::{CWD, ResolveFlags, openat2};
    use rustix::fs::{Mode, OFlags};
    #[cfg(target_vendor = "apple")]
    use rustix::fs::{getpath, open, openat};
    #[cfg(target_vendor = "apple")]
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    // Darwin rejects a flag mask that combines NOFOLLOW_ANY and NOFOLLOW.
    #[cfg(target_vendor = "apple")]
    const NOFOLLOW: OFlags = OFlags::NOFOLLOW_ANY;
    #[cfg(not(target_vendor = "apple"))]
    const NOFOLLOW: OFlags = OFlags::NOFOLLOW;

    const DIRECTORY: OFlags = OFlags::RDONLY
        .union(NOFOLLOW)
        .union(OFlags::CLOEXEC)
        .union(OFlags::DIRECTORY);
    const LEAF: OFlags = OFlags::RDONLY
        .union(NOFOLLOW)
        .union(OFlags::CLOEXEC)
        .union(OFlags::NONBLOCK);

    pub(super) fn open_root(path: &Path) -> io::Result<File> {
        let path = path.canonicalize()?;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let fd = openat2(
            CWD,
            path,
            DIRECTORY,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )?;
        #[cfg(target_vendor = "apple")]
        let fd = open(path, DIRECTORY, Mode::empty())?;
        Ok(fd.into())
    }

    pub(super) fn open_file(root: &File, path: &str) -> io::Result<(File, u64)> {
        let device = root.metadata()?.dev();
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let open_relative = |flags| {
            openat2(
                root,
                path,
                flags,
                Mode::empty(),
                ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
            )
            .map(File::from)
        };
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let file = open_relative(LEAF)?;
        #[cfg(target_vendor = "apple")]
        let file = File::from(openat(root, path, LEAF, Mode::empty())?);
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 || meta.dev() != device {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // A now-unlinked workspace alias must not authorize reading a surviving inode.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let current = open_relative(OFlags::PATH | OFlags::CLOEXEC)?.metadata()?;
        #[cfg(target_vendor = "apple")]
        let current = {
            // Check the opened file's current location, not a canonicalized request path.
            let root_path = getpath(root)?;
            let file_path = getpath(&file)?;
            let file_path = Path::new(OsStr::from_bytes(file_path.as_bytes()));
            if !file_path.starts_with(Path::new(OsStr::from_bytes(root_path.as_bytes()))) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            file_path.symlink_metadata()?
        };
        if current.dev() != device || current.ino() != meta.ino() || current.nlink() != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok((file, meta.len()))
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    windows
)))]
mod platform {
    use super::*;

    pub(super) fn open_root(_: &Path) -> io::Result<File> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn open_file(_: &File, _: &str) -> io::Result<(File, u64)> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    };
    use std::path::{Component, Prefix};
    use std::ptr::null_mut;
    use windows_sys::Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{FILE_NON_DIRECTORY_FILE, FILE_SYNCHRONOUS_IO_NONALERT, NtOpenFile},
    };
    use windows_sys::Win32::{
        Foundation::{OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, UNICODE_STRING},
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
            FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_READ, FILE_SHARE_WRITE,
            FILE_TYPE_DISK, GetFileInformationByHandle, GetFileType, SYNCHRONIZE,
        },
        System::IO::IO_STATUS_BLOCK,
    };

    fn is_drive_path(path: &Path) -> bool {
        matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    }

    pub(super) fn open_root(path: &Path) -> io::Result<File> {
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        if !is_drive_path(path) {
            return Err(denied());
        }
        let path = path.canonicalize()?;
        if !is_drive_path(&path) {
            return Err(denied());
        }
        let file = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let attrs = file_info(&file)?.dwFileAttributes;
        if attrs & FILE_ATTRIBUTE_DIRECTORY == 0 || attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(denied());
        }
        Ok(file)
    }

    pub(super) fn open_file(root: &File, path: &str) -> io::Result<(File, u64)> {
        let mut name: Vec<u16> = path.replace('/', "\\").encode_utf16().collect();
        let length = (name.len() * 2) as u16; // WorkspaceRead bounds the path to 4096 bytes.
        let mut name = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: name.as_mut_ptr(),
        };
        let attrs = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: root.as_raw_handle(),
            ObjectName: &mut name,
            Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            ..Default::default()
        };
        let mut status = IO_STATUS_BLOCK::default();
        let mut handle = null_mut();
        // SAFETY: All NT inputs and out-pointers are valid for this synchronous open.
        // The root is a live directory handle, and name buffers outlive the call.
        let result = unsafe {
            NtOpenFile(
                &mut handle,
                FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                &attrs,
                &mut status,
                FILE_SHARE_READ,
                FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
            )
        };
        if result < 0 || handle.is_null() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // SAFETY: A successful NtOpenFile returned a new owned handle.
        let file = unsafe { File::from_raw_handle(handle) };
        let info = file_info(&file)?;
        if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0
            || info.nNumberOfLinks != 1
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok((
            file,
            (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
        ))
    }

    fn file_info(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: The handle remains live and info is a correctly sized out-parameter.
        if unsafe {
            GetFileType(file.as_raw_handle()) == FILE_TYPE_DISK
                && GetFileInformationByHandle(file.as_raw_handle(), &mut info) != 0
        } {
            Ok(info)
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }
}
