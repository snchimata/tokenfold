use super::{LABEL, TokenFoldError, problem};
use rustix::fs::{Mode, OFlags};
use std::fs::{self, File, Metadata};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use tokenfold_core::{private_file, retrieval_store::hex_sha256};

const MAX_BYTES: usize = 16 * 1024;
const FOREIGN: &str = "refusing an unverified LaunchAgent definition";
const UNSAFE: &str = "service paths must be trusted ordinary files in safe directories";

#[derive(PartialEq, Eq)]
pub(super) struct Plist {
    pub(super) args: Vec<String>,
    pub(super) generation: String,
    identity: Option<(u64, u64)>,
}

fn literal(path: &Path) -> Result<String, TokenFoldError> {
    let value = path.to_str().ok_or_else(|| problem(UNSAFE))?;
    if !path.is_absolute()
        || value
            .split('/')
            .skip(1)
            .any(|s| matches!(s, "" | "." | ".."))
        || value
            .chars()
            .any(|c| c.is_control() || matches!(c, '&' | '<' | '>' | '\u{fffe}' | '\u{ffff}'))
    {
        return Err(problem(UNSAFE));
    }
    Ok(value.into())
}

fn inode(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

fn check_parent(path: &Path, uid: u32, managed: bool) -> Result<(), TokenFoldError> {
    let parent = path.parent().ok_or_else(|| problem(UNSAFE))?;
    if !path.is_absolute()
        || private_file::effective_uid() != uid
        || fs::canonicalize(parent)?.as_os_str() != parent.as_os_str()
    {
        return Err(problem(UNSAFE));
    }
    for dir in parent.ancestors() {
        let meta = fs::symlink_metadata(dir)?;
        let sticky = dir != parent && meta.uid() == 0 && meta.mode() & 0o1000 != 0;
        if !meta.is_dir()
            || (meta.uid() != uid && meta.uid() != 0)
            || (dir == parent && managed && meta.uid() != uid)
            || (meta.mode() & 0o022 != 0 && !sticky)
        {
            return Err(problem(UNSAFE));
        }
    }
    // A Mac home or Library ancestor can have a system deny-delete ACL.
    #[cfg(target_os = "macos")]
    private_file::verify_no_extended_acl(&File::open(parent)?)?;
    Ok(())
}

impl Plist {
    pub(super) fn new(proxy: &Path, config: &Path) -> Result<Self, TokenFoldError> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| problem("cannot generate service identity"))?;
        Self::definition(
            proxy,
            config,
            format!("{:032x}", u128::from_ne_bytes(nonce)),
        )
    }

    fn definition(proxy: &Path, config: &Path, generation: String) -> Result<Self, TokenFoldError> {
        Ok(Self {
            args: vec![
                literal(proxy)?,
                "--config".into(),
                literal(config)?,
                "--bind".into(),
                "127.0.0.1:8787".into(),
            ],
            generation,
            identity: None,
        })
    }

    pub(super) fn verify_inputs(&self, uid: u32) -> Result<(), TokenFoldError> {
        for index in [0, 2] {
            let path = Path::new(&self.args[index]);
            check_parent(path, uid, false)?;
            let before = fs::symlink_metadata(path)?;
            if !before.is_file() {
                return Err(problem(UNSAFE));
            }
            let file = File::from(
                rustix::fs::open(
                    path,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(std::io::Error::from)?,
            );
            let meta = file.metadata()?;
            if !meta.is_file()
                || inode(&meta) != inode(&before)
                || (meta.uid() != uid && meta.uid() != 0)
                || meta.nlink() != 1
                || meta.mode() & 0o6022 != 0
                || (index == 0 && meta.mode() & 0o111 == 0)
            {
                return Err(problem(UNSAFE));
            }
            #[cfg(target_os = "macos")]
            private_file::verify_no_extended_acl(&file)?;
        }
        Ok(())
    }

    fn xml(&self) -> String {
        let proxy = &self.args[0];
        let config = &self.args[2];
        let generation = &self.generation;
        let digest = hex_sha256(format!("{generation}\n{proxy}\n{config}").as_bytes());
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Tokenfold managed LaunchAgent v1 {digest} -->
<plist version="1.0"><dict>
<key>Label</key><string>{LABEL}</string>
<key>Program</key><string>{proxy}</string>
<key>ProgramArguments</key><array>
<string>{proxy}</string>
<string>--config</string>
<string>{config}</string>
<string>--bind</string>
<string>127.0.0.1:8787</string>
</array>
<key>EnvironmentVariables</key><dict><key>TOKENFOLD_SERVICE_ID</key>
<string>{generation}</string>
</dict>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
<key>ThrottleInterval</key><integer>2</integer>
</dict></plist>
"#
        )
    }

    pub(super) fn read(path: &Path, uid: u32) -> Result<Option<Self>, TokenFoldError> {
        check_parent(path, uid, true)?;
        let before = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let file = private_file::open_readonly(path).map_err(|_| problem(FOREIGN))?;
        let meta = file.metadata()?;
        if inode(&before) != inode(&meta) || meta.mode() & 0o7777 != 0o600 {
            return Err(problem(FOREIGN));
        }
        let mut body = String::new();
        file.take(MAX_BYTES as u64 + 1)
            .read_to_string(&mut body)
            .map_err(|_| problem(FOREIGN))?;
        if body.len() > MAX_BYTES {
            return Err(problem(FOREIGN));
        }
        // Extract only our literal fields; accept no other XML, even an equivalent plist.
        let fields: Vec<_> = body
            .lines()
            .filter_map(|line| line.strip_prefix("<string>")?.strip_suffix("</string>"))
            .take(7)
            .collect();
        let [proxy, _, config, _, _, generation] = fields.as_slice() else {
            return Err(problem(FOREIGN));
        };
        if generation.len() != 32
            || !generation
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(problem(FOREIGN));
        }
        let mut plist =
            Self::definition(Path::new(proxy), Path::new(config), (*generation).into())?;
        if plist.xml() != body || inode(&fs::symlink_metadata(path)?) != inode(&meta) {
            return Err(problem(FOREIGN));
        }
        plist.identity = Some(inode(&meta));
        Ok(Some(plist))
    }

    pub(super) fn install(&self, path: &Path, uid: u32) -> Result<(), TokenFoldError> {
        check_parent(path, uid, true)?;
        let body = self.xml();
        if self.identity.is_some() || body.len() > MAX_BYTES {
            return Err(problem(FOREIGN));
        }
        let stage = path.with_extension(format!("{}.tmp", self.generation));
        let mut file = private_file::create_new(&stage)?;
        let original = inode(&file.metadata()?);
        let result = (|| {
            file.write_all(body.as_bytes())?;
            file.sync_all()?;
            let staged = private_file::open_readonly(&stage)?.metadata()?;
            if inode(&staged) != original || staged.mode() & 0o7777 != 0o600 {
                return Err(problem(FOREIGN));
            }
            private_file::publish_new(&stage, path)?;
            Ok(())
        })();
        if result.is_err() && fs::symlink_metadata(&stage).is_ok_and(|m| inode(&m) == original) {
            fs::remove_file(stage)?;
        }
        result
    }

    pub(super) fn remove(&self, path: &Path, uid: u32) -> Result<(), TokenFoldError> {
        if Self::read(path, uid)?.as_ref() != Some(self) {
            return Err(problem(FOREIGN));
        }
        fs::remove_file(path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};

    #[test]
    fn exact_launchagent_refuses_edited_or_replaced_definitions() {
        let uid = private_file::effective_uid();
        let plist = Plist::new(
            Path::new("/opt/Tool Folder/proxy"),
            Path::new("/opt/config"),
        )
        .unwrap();
        let dir = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(&plist.generation);
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let path = dir.join("test.plist");
        assert!(Plist::read(&path, uid).unwrap().is_none());
        plist.install(&path, uid).unwrap();
        let original = Plist::read(&path, uid).unwrap().unwrap();
        assert_eq!(original.args, plist.args);
        assert_eq!(original.generation, plist.generation);
        assert!(plist.install(&path, uid).is_err());
        assert!(Plist::read(&path, uid.wrapping_add(1)).is_err());
        let other = dir.join("other");
        fs::hard_link(&path, &other).unwrap();
        assert!(Plist::read(&path, uid).is_err());
        fs::remove_file(&other).unwrap();
        symlink(&path, &other).unwrap();
        assert!(Plist::read(&other, uid).is_err());
        fs::remove_file(&other).unwrap();
        let body = fs::read_to_string(&path).unwrap();
        for edit in [
            body.replace("/opt/config", "/opt/other"),
            body.replace("<true/>", "<false/>"),
            "x".repeat(MAX_BYTES + 1),
        ] {
            fs::write(&path, edit).unwrap();
            assert!(original.remove(&path, uid).is_err());
        }
        fs::write(&path, &body).unwrap();
        fs::rename(&path, &other).unwrap();
        plist.install(&path, uid).unwrap();
        assert!(original.remove(&path, uid).is_err());
        Plist::read(&path, uid)
            .unwrap()
            .unwrap()
            .remove(&path, uid)
            .unwrap();
        fs::remove_file(other).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn launchagent_inputs_require_literal_trusted_paths() {
        for bad in [
            "proxy",
            "/opt/../proxy",
            "/opt//proxy",
            "/bad&name",
            "/bad<xml>",
            "/bad\nline",
        ] {
            assert!(Plist::new(Path::new(bad), Path::new("/config")).is_err());
        }
        let uid = private_file::effective_uid();
        let dir = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(tokenfold_core::stats::generate_request_id());
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let proxy = dir.join("proxy");
        let config = dir.join("config");
        let plist = Plist::new(&proxy, &config).unwrap();
        fs::write(&proxy, b"").unwrap();
        fs::write(&config, b"").unwrap();
        fs::set_permissions(&proxy, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
        plist.verify_inputs(uid).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(plist.verify_inputs(uid).is_err());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_file(&config).unwrap();
        symlink(&proxy, &config).unwrap();
        assert!(plist.verify_inputs(uid).is_err());
        fs::remove_file(config).unwrap();
        fs::remove_file(proxy).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
