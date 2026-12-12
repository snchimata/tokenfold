use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::{
    fs::{MetadataExt, PermissionsExt},
    net::UnixListener,
};
use std::path::{Component, Path, PathBuf};

use rustix::fs::{CWD, Mode, OFlags, mkdirat, openat};

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

fn unsafe_path() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "unsafe Unix socket path")
}

fn verify(directory: &File, owner: u32, final_parent: bool) -> io::Result<()> {
    let metadata = directory.metadata()?;
    let mode = metadata.mode();
    let uid = metadata.uid();
    if if final_parent {
        uid != owner || mode & 0o777 != 0o700
    } else {
        // A trusted root-owned sticky parent (e.g. /tmp) protects its owned children from
        // other users' rename/unlink operations. Every child is checked in turn below.
        (uid != 0 && uid != owner) || (mode & 0o022 != 0 && !(uid == 0 && mode & 0o1000 != 0))
    } {
        return Err(unsafe_path());
    }
    #[cfg(target_os = "macos")]
    crate::private_file::verify_no_extended_acl(directory)?;
    Ok(())
}

pub(crate) fn prepare(path: &Path) -> io::Result<PathBuf> {
    let run = tokenfold_core::paths::proxy_run_dir().ok_or_else(unsafe_path)?;
    let name = path
        .file_name()
        .filter(|_| path.is_absolute() && path.parent() == Some(run.as_path()))
        .ok_or_else(unsafe_path)?;
    let owner = crate::private_file::effective_uid();
    let mut directory = File::from(openat(CWD, "/", DIR_FLAGS, Mode::empty())?);
    verify(&directory, owner, false)?;
    let mut components = run.components().skip(1).peekable();
    while let Some(component) = components.next() {
        let Component::Normal(entry) = component else {
            return Err(unsafe_path());
        };
        let fd = match openat(&directory, entry, DIR_FLAGS, Mode::empty()) {
            Err(rustix::io::Errno::NOENT) => {
                match mkdirat(&directory, entry, Mode::RWXU) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(error) => return Err(error.into()),
                }
                openat(&directory, entry, DIR_FLAGS, Mode::empty())?
            }
            result => result?,
        };
        directory = File::from(fd);
        verify(&directory, owner, components.peek().is_none())?;
    }
    Ok(run.join(name))
}

pub(crate) fn listen(
    path: &Path,
) -> Result<tiny_http::Server, Box<dyn std::error::Error + Send + Sync>> {
    // The verified 0700 parent blocks traversal before chmod, without changing the process umask.
    // Bind never replaces an existing inode. Only clean up after a successful bind of our own.
    let listener = UnixListener::bind(path)?;
    let server = fs::set_permissions(path, Permissions::from_mode(0o600))
        .map_err(Into::into)
        .and_then(|()| tiny_http::Server::from_listener(listener, None));
    if server.is_err() {
        let _ = fs::remove_file(path);
    }
    server
}
