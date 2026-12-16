//! Trusted, data-only provider exclusions. Authenticate the bytes we parse, not a pathname.

use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{TokenFoldError, features::is_digest, retrieval_store::hex_sha256};

const MAX_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Deserialize, Serialize, Ord, PartialOrd, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProtectionRule {
    pub kind: String,
    pub tool: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    path: PathBuf,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pack {
    version: u8,
    protect: Vec<ProtectionRule>,
}

pub(super) fn load(value: &toml::Value) -> Result<BTreeSet<ProtectionRule>, TokenFoldError> {
    let invalid =
        || TokenFoldError::ConfigError("invalid or unverified policy.protection_pack".into());
    let pin: Pin = value.clone().try_into().map_err(|_| invalid())?;
    if !is_digest(&pin.sha256) || !pin.path.is_absolute() {
        return Err(invalid());
    }
    let bytes = read_pack(&pin.path).ok_or_else(invalid)?;
    if hex_sha256(&bytes) != pin.sha256 {
        return Err(invalid());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
    let pack: Pack = toml::from_str(text).map_err(|_| invalid())?;
    if pack.version != 1 || !(1..=256).contains(&pack.protect.len()) {
        return Err(invalid());
    }
    let mut rules = BTreeSet::new();
    for rule in pack.protect {
        if !matches!(
            rule.kind.as_str(),
            "*" | "json_text" | "json_object" | "build_log" | "diff" | "prose"
        ) || rule.tool.is_empty()
            || rule.tool.len() > 256
            || rule.tool.trim() != rule.tool
            || rule.tool.chars().any(char::is_control)
            || (rule.tool.contains('*') && rule.tool != "*")
            || !rules.insert(rule)
        {
            return Err(invalid());
        }
    }
    Ok(rules)
}

fn read_pack(path: &Path) -> Option<Vec<u8>> {
    let mut options = OpenOptions::new();
    // Do not follow a swapped link or block opening a FIFO after the metadata check.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NOFOLLOW | O_NONBLOCK, as in stats::open_probe_lock.
        let flags = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", _) => 0x100 | 0x4,
            ("linux", "aarch64") => 0x8000 | 0x800,
            ("linux", "x86_64") => 0x20000 | 0x800,
            _ => return None,
        };
        options.custom_flags(flags);
    }
    #[cfg(windows)]
    {
        use std::{
            os::windows::fs::OpenOptionsExt,
            path::{Component, Prefix},
        };
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return None;
        };
        if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
            return None;
        }
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let regular = |meta: fs::Metadata| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return false;
            }
        }
        meta.is_file() && meta.len() <= MAX_BYTES
    };
    if !regular(fs::symlink_metadata(path).ok()?) {
        return None;
    }
    let file = options.read(true).open(path).ok()?;
    if !regular(file.metadata().ok()?) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_BYTES).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PolicySection;

    const VALID: &str = "version=1\n[[protect]]\nkind='json_text'\ntool='search'\n[[protect]]\nkind='*'\ntool='*'\n";

    #[test]
    fn protection_pack_verifies_exact_bytes_and_rejects_invalid_rules_privately() {
        let dir = std::env::temp_dir().join(format!("private-pack-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("rules.toml");
        let policy = |path: &Path, data: &str| {
            toml::from_str::<PolicySection>(&format!(
                "protection_pack = {{path = {}, sha256 = '{}'}}",
                toml::Value::String(path.to_str().unwrap().into()),
                hex_sha256(data.as_bytes())
            ))
            .unwrap()
        };
        let rejects = |policy: PolicySection| {
            let error = policy.tool_policy().unwrap_err();
            assert!(
                matches!(error, TokenFoldError::ConfigError(ref msg) if msg == "invalid or unverified policy.protection_pack")
            );
        };
        fs::write(&path, VALID).unwrap();
        let rules = policy(&path, VALID).tool_policy().unwrap().protection_rules;
        assert_eq!(rules.len(), 2);
        assert!(
            rules
                .iter()
                .any(|r| r.kind == "json_text" && r.tool == "search")
        );
        rejects(policy(Path::new("relative.toml"), VALID));
        rejects(policy(&dir, VALID));
        #[cfg(unix)]
        {
            let link = dir.join("link");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            rejects(policy(&link, VALID));
            fs::remove_file(link).unwrap();
        }
        fs::write(&path, format!("{VALID}\n")).unwrap();
        rejects(policy(&path, VALID));
        for bad in [
            VALID.replace("version=1", "version=2"),
            VALID.replace("json_text", "unknown"),
            VALID.replace("search", "s*"),
            VALID.replace("search", ""),
            format!("{VALID}run='private-command'"),
            format!("{VALID}[[protect]]\nkind='*'\ntool='*'"),
            format!("{VALID}#{}", "x".repeat(MAX_BYTES as usize)),
        ] {
            fs::write(&path, &bad).unwrap();
            rejects(policy(&path, &bad));
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
