//! Shared on-disk discovery record and /health identity for native proxies.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::{Preset, paths};

/// Maximum size of local registry records and identity responses.
pub const MAX_RECORD_BYTES: u64 = 4096;

/// Revision of the eligibility checks used by both launcher and publisher.
pub const LAUNCH_REUSE_CONTRACT: u8 = 4;

/// Internal marker for an owned proxy restricted to the launcher's Codex bearer.
pub const LAUNCH_CODEX_API_ENV: &str = "TOKENFOLD_LAUNCH_CODEX_API";

/// Internal marker for an owned, stateless Copilot BYOK passthrough proxy.
pub const LAUNCH_COPILOT_ENV: &str = "TOKENFOLD_LAUNCH_COPILOT";

/// Internal marker for a launcher-owned Claude cloud route.
pub const LAUNCH_CLAUDE_CLOUD_ENV: &str = "TOKENFOLD_LAUNCH_CLAUDE_CLOUD";

/// Only literal project IDs or numbers may form a Vertex route.
pub fn vertex_project_origin(project: &str, location: &str) -> Option<String> {
    let lower = |byte: u8| byte.is_ascii_lowercase();
    let lowercase_alnum = |byte: u8| lower(byte) || byte.is_ascii_digit();
    let project_id = (6..=30).contains(&project.len())
        && project.bytes().next().is_some_and(lower)
        && project.bytes().last().is_some_and(lowercase_alnum)
        && project
            .bytes()
            .all(|byte| lowercase_alnum(byte) || byte == b'-');
    let project_number = project
        .bytes()
        .next()
        .is_some_and(|byte| matches!(byte, b'1'..=b'9'))
        && project.bytes().all(|byte| byte.is_ascii_digit())
        && project.parse::<u64>().is_ok();
    if !(project_id || project_number) {
        return None;
    }
    crate::models::vertex_origin_for_location(location)
}

fn foundry_origin(resource: &str) -> Option<String> {
    ((2..=63).contains(&resource.len())
        && !resource.starts_with('-')
        && !resource.ends_with('-')
        && resource
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
    .then(|| format!("https://{resource}.services.ai.azure.com"))
}

/// Derive the same pinned origin independently in the launcher and its proxy.
pub fn claude_cloud_origin(backend: &str) -> Option<String> {
    let read = |name: &str| std::env::var(name).ok();
    match backend {
        "foundry" => foundry_origin(&read("ANTHROPIC_FOUNDRY_RESOURCE")?),
        "vertex" => vertex_project_origin(
            &read("ANTHROPIC_VERTEX_PROJECT_ID")?,
            &read("CLOUD_ML_REGION")?,
        ),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyIdentity {
    pub service: String,
    pub version: String,
    pub preset: Preset,
    pub pid: u32,
    pub instance_id: String,
    pub upstream_sha256: String,
    pub registered: bool,
    /// Old records and parent-owned or otherwise incompatible proxies cannot be borrowed.
    #[serde(default)]
    pub reusable: bool,
    /// Missing on proxies that cannot attest the current reuse checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse_contract: Option<u8>,
    /// A launcher must not borrow a proxy with different client compaction accounting.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub uncompressed_client_usage: bool,
    /// A Codex launcher requires explicit confirmation that bearer pinning is active.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub codex_api_key_only: bool,
    /// The owned Copilot proxy has pinned the provider bearer and disabled rewrites.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub copilot_passthrough: bool,
    /// Present only for an owned, origin-pinned Claude cloud launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_cloud: Option<String>,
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
            reusable: false,
            reuse_contract: None,
            uncompressed_client_usage: false,
            codex_api_key_only: false,
            copilot_passthrough: false,
            claude_cloud: None,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyRun {
    pub bind: SocketAddr,
    #[serde(flatten)]
    pub identity: ProxyIdentity,
}

/// Enumerate a bounded set of registered ports, without opening arbitrary registry entries.
pub fn registered_ports() -> Vec<u16> {
    let Some(dir) = paths::proxy_run_dir().and_then(|path| fs::read_dir(path).ok()) else {
        return Vec::new();
    };
    let mut ports: Vec<u16> = dir
        .filter_map(|entry| {
            let name = entry.ok()?.file_name();
            let name = name
                .to_str()?
                .strip_prefix("proxy-")?
                .strip_suffix(".json")?;
            name.parse()
                .ok()
                .filter(|port: &u16| *port != 0 && port.to_string() == name)
        })
        // Closed ports keep their lock files; bound the candidates, not those directory entries.
        .take(128)
        .collect();
    ports.sort_unstable();
    ports
}

/// Read only a regular, size-limited record with a held registration lock.
/// This is local discovery, not authentication: callers must check the live endpoint too.
pub fn read_held_run(port: u16) -> Option<ProxyRun> {
    read_held_run_in(&paths::proxy_run_dir()?, port)
}

/// Read a held record from an explicitly selected absolute registry directory.
#[doc(hidden)]
pub fn read_held_run_in(root: &Path, port: u16) -> Option<ProxyRun> {
    match read_registration_in(root, port, false)? {
        Registration::Held(run) => Some(run),
        Registration::Stale => None,
    }
}

/// A stale registration is not a claim about PID liveness or permission to delete files.
#[doc(hidden)]
pub enum Registration {
    Held(ProxyRun),
    Stale,
}

/// Inspect a bounded registry entry for doctor. Invalid or unreadable entries return None.
#[doc(hidden)]
pub fn read_registration(port: u16) -> Option<Registration> {
    read_registration_in(&paths::proxy_run_dir()?, port, true)
}

fn read_registration_in(root: &Path, port: u16, diagnostic: bool) -> Option<Registration> {
    if !root.is_absolute() || port == 0 {
        return None;
    }
    let path = root.join(format!("proxy-{port}.json"));
    let lock_path = path.with_extension("lock");
    for file in [&path, &lock_path] {
        if !fs::symlink_metadata(file).ok()?.file_type().is_file() {
            return None;
        }
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path)
        .ok()?;
    let held = match lock.try_lock() {
        Err(fs::TryLockError::WouldBlock) => true,
        Ok(()) if diagnostic => false,
        _ => return None,
    };
    let mut record = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut record)
        .ok()?;
    if record.len() as u64 > MAX_RECORD_BYTES {
        return None;
    }
    let run: ProxyRun = serde_json::from_slice(&record).ok()?;
    if run.bind.port() != port || !run.identity.registered {
        return None;
    }
    if diagnostic
        && (run.identity.service != "tokenfold-proxy"
            || run.identity.pid == 0
            || run.identity.instance_id.is_empty())
    {
        return None;
    }
    Some(if held {
        Registration::Held(run)
    } else {
        Registration::Stale
    })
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
    #[test]
    fn cloud_origins_reject_authority_and_path_injection() {
        assert_eq!(
            super::foundry_origin("my-resource").as_deref(),
            Some("https://my-resource.services.ai.azure.com")
        );
        for resource in [
            "a.b",
            "evil@other",
            "a/b",
            "-bad",
            "bad-",
            "a:b",
            "a?b",
            "a#b",
        ] {
            assert!(super::foundry_origin(resource).is_none());
        }
        assert!(super::vertex_project_origin("valid-project", "global").is_some());
        assert!(super::vertex_project_origin("valid-project/other", "global").is_none());
        assert!(super::vertex_project_origin("valid-project", "us-east5.evil").is_none());
    }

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
        assert!(matches!(
            read_registration_in(&root, addr.port(), true),
            Some(Registration::Held(ref run)) if *run == record
        ));
        assert_eq!(read_held_run_in(&root, addr.port()), Some(record));
        assert!(read_held_run_in(&root.join("different-profile"), addr.port()).is_none());
        assert!(read_held_run_in(Path::new("relative"), addr.port()).is_none());
        let second = ProxyIdentity::new("fixture", Preset::Aggressive, "second".into(), true);
        assert!(ProxyRegistration::publish_in(&root, addr, &second).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        drop(owner);
        assert!(!path.exists());
        assert!(read_held_run_in(&root, addr.port()).is_none());
        fs::write(&path, &before).unwrap();
        assert!(matches!(
            read_registration_in(&root, addr.port(), true),
            Some(Registration::Stale)
        ));
        assert!(read_held_run_in(&root, addr.port()).is_none());
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::write(&path, b"not a registration").unwrap();
        assert!(read_registration_in(&root, addr.port(), true).is_none());
        let owner = ProxyRegistration::publish_in(&root, addr, &second).unwrap();
        let record: ProxyRun = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(record.identity, second);
        drop(owner);
        fs::remove_file(path.with_extension("lock")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
