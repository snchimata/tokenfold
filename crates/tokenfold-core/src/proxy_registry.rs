//! Shared on-disk discovery record and /health identity for native proxies.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::{Preset, paths};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyIdentity {
    pub service: String,
    pub version: String,
    pub preset: Preset,
    pub pid: u32,
    pub instance_id: String,
    pub upstream_sha256: String,
    pub registered: bool,
}

impl ProxyIdentity {
    pub fn new(version: &str, preset: Preset, upstream_sha256: String, registered: bool) -> Self {
        let pid = std::process::id();
        // Distinguishes process incarnations; not an authentication credential.
        let started = SystemTime::UNIX_EPOCH
            .elapsed()
            .unwrap_or_default()
            .as_nanos();
        Self {
            service: "tokenfold-proxy".into(),
            version: version.into(),
            preset,
            pid,
            instance_id: format!("{pid}-{started:x}"),
            upstream_sha256,
            registered,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyRun {
    pub bind: SocketAddr,
    #[serde(flatten)]
    pub identity: ProxyIdentity,
}

/// Holds the port-specific lock until the owner stops serving.
pub struct ProxyRegistration {
    path: PathBuf,
    _lock: File,
}

impl ProxyRegistration {
    pub fn publish(bind: SocketAddr, identity: &ProxyIdentity) -> io::Result<Self> {
        let root = paths::proxy_run_dir()
            .ok_or_else(|| io::Error::other("proxy registry needs an absolute data root"))?;
        Self::publish_in(&root, bind, identity)
    }

    fn publish_in(root: &Path, bind: SocketAddr, identity: &ProxyIdentity) -> io::Result<Self> {
        if bind.port() == 0 || !identity.registered {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "proxy must be bound and stateful",
            ));
        }
        fs::create_dir_all(root)?;
        let path = root.join(format!("proxy-{}.json", bind.port()));
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let staging = path.with_extension("next");
        // A crash may leave an old stage. Only the next lock owner can replace it.
        if let Err(error) = fs::remove_file(&staging)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)?;
        let record = ProxyRun {
            bind,
            identity: identity.clone(),
        };
        let written = serde_json::to_writer(&file, &record)
            .map_err(io::Error::other)
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = written.and_then(|()| fs::rename(&staging, &path)) {
            let _ = fs::remove_file(&staging);
            return Err(error);
        }
        Ok(Self { path, _lock: lock })
    }
}

impl Drop for ProxyRegistration {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        // Keep the lock filename: unlinking a locked file can let a peer lock a different inode.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_owner_wins_and_can_replace_a_stale_record_and_stage() {
        let addr = "127.0.0.1:40987".parse().unwrap();
        let first = ProxyIdentity::new("fixture", Preset::Balanced, "first".into(), true);
        let root = std::env::temp_dir().join(format!("tf-proxy-registry-{}", first.instance_id));
        fs::create_dir(&root).unwrap();
        let path = root.join("proxy-40987.json");
        fs::write(&path, b"stale record").unwrap();
        fs::write(path.with_extension("next"), b"partial record").unwrap();
        let owner = ProxyRegistration::publish_in(&root, addr, &first).unwrap();
        let before = fs::read(&path).unwrap();
        let record: ProxyRun = serde_json::from_slice(&before).unwrap();
        assert_eq!(record.identity, first);
        let second = ProxyIdentity::new("fixture", Preset::Aggressive, "second".into(), true);
        assert!(ProxyRegistration::publish_in(&root, addr, &second).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        drop(owner);
        assert!(!path.exists());
        let owner = ProxyRegistration::publish_in(&root, addr, &second).unwrap();
        let record: ProxyRun = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(record.identity, second);
        drop(owner);
        fs::remove_file(path.with_extension("lock")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
