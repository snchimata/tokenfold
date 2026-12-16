//! A conversation cannot change steering arms on a restart or a settings change.
//! Never evict a live pin to admit a new session; refuse new sessions at capacity.

use crate::private_file;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::path::Path;
use std::sync::Mutex;
use tokenfold_core::holdout::{Arm, assign_fraction};

const LIMIT: usize = 10_000;
// v1: SHA-256(session), level, arm, SHA-256(preceding 34 bytes).
const RECORD: usize = 66;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pin {
    pub level: u8,
    pub arm: Arm,
}

#[derive(Debug)]
pub(crate) struct Pins {
    level: u8,
    holdout: f64,
    ledger: Mutex<Ledger>,
}

#[derive(Debug)]
struct Ledger {
    file: File,
    pins: HashMap<[u8; 32], Pin>,
}

impl Pins {
    pub(crate) fn open(level: u8, holdout: f64) -> io::Result<Self> {
        Self::load(
            &tokenfold_core::paths::data_dir().join("steering"),
            level,
            holdout,
        )
    }

    fn load(dir: &Path, level: u8, holdout: f64) -> io::Result<Self> {
        if !dir.is_absolute() || !(1..=4).contains(&level) || !(0.0..=1.0).contains(&holdout) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.recursive(true).create(dir)?;
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.uid() != private_file::effective_uid() || meta.mode() & 0o077 != 0 {
                return Err(ErrorKind::PermissionDenied.into());
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes()
                & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                != 0
            {
                return Err(ErrorKind::PermissionDenied.into());
            }
        }
        let mut file = private_file::open(&dir.join("pins.v1"))?;
        file.try_lock().map_err(io::Error::from)?;
        let mut bytes = Vec::new();
        (&mut file)
            .take((LIMIT * RECORD + 1) as u64)
            .read_to_end(&mut bytes)?;
        let (records, remainder) = bytes.as_chunks::<RECORD>();
        if !remainder.is_empty() {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut pins = HashMap::new();
        for row in records {
            let mut key = [0; 32];
            key.copy_from_slice(&row[..32]);
            let level = row[32];
            let arm = match row[33] {
                0 => Arm::Control,
                1 => Arm::Treatment,
                _ => return Err(ErrorKind::InvalidData.into()),
            };
            if !(1..=4).contains(&level)
                || Sha256::digest(&row[..34])[..] != row[34..]
                || pins.insert(key, Pin { level, arm }).is_some()
            {
                return Err(ErrorKind::InvalidData.into());
            }
        }
        Ok(Self {
            level,
            holdout,
            ledger: Mutex::new(Ledger { file, pins }),
        })
    }

    // Existing pins never change, and concurrent first turns share this instance's level.
    pub(crate) fn level_for(&self, session: &str) -> io::Result<u8> {
        let key: [u8; 32] = Sha256::digest(session.as_bytes()).into();
        let ledger = self.ledger.lock().map_err(|_| ErrorKind::Other)?;
        Ok(ledger.pins.get(&key).map_or(self.level, |pin| pin.level))
    }

    pub(crate) fn pin(&self, session: &str) -> io::Result<Pin> {
        let key: [u8; 32] = Sha256::digest(session.as_bytes()).into();
        let mut ledger = self.ledger.lock().map_err(|_| ErrorKind::Other)?;
        if let Some(pin) = ledger.pins.get(&key) {
            return Ok(*pin);
        }
        let pin = Pin {
            level: self.level,
            arm: assign_fraction(session, self.holdout).ok_or(ErrorKind::InvalidInput)?,
        };
        // A partial or unsynced append must prevent further writes until a verified reopen.
        if ledger.pins.len() >= LIMIT
            || ledger.file.metadata()?.len() != (ledger.pins.len() * RECORD) as u64
        {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut row = [0u8; RECORD];
        row[..32].copy_from_slice(&key);
        row[32] = pin.level;
        row[33] = u8::from(pin.arm == Arm::Treatment);
        let checksum = Sha256::digest(&row[..34]);
        row[34..].copy_from_slice(&checksum);
        ledger.file.write_all(&row)?;
        ledger.file.sync_all()?;
        ledger.pins.insert(key, pin);
        Ok(pin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steering_pins_survive_restart_races_and_reject_corruption() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("tokenfold-pins-{}-{nonce}", std::process::id()));
        let path = dir.join("pins.v1");
        let session = "private-session-canary";
        let first = Pin {
            level: 2,
            arm: Arm::Treatment,
        };
        {
            let pins = Pins::load(&dir, 2, 0.0).unwrap();
            assert!(Pins::load(&dir, 1, 1.0).is_err());
            assert!(pins.pin(" ").is_err());
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| assert_eq!(pins.pin(session).unwrap(), first));
                }
            });
        }
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes.len(), RECORD);
        assert!(
            !bytes
                .windows(session.len())
                .any(|s| s == session.as_bytes())
        );
        {
            let pins = Pins::load(&dir, 4, 1.0).unwrap();
            assert_eq!(pins.pin(session).unwrap(), first);
            assert_eq!(
                pins.pin("new").unwrap(),
                Pin {
                    level: 4,
                    arm: Arm::Control
                }
            );
        }
        let mut damaged = bytes.clone();
        damaged[32] = 4;
        fs::write(&path, damaged).unwrap();
        assert!(Pins::load(&dir, 1, 0.5).is_err());
        fs::write(&path, bytes.repeat(2)).unwrap();
        assert!(Pins::load(&dir, 1, 0.5).is_err());
        fs::write(&path, &bytes[..RECORD - 1]).unwrap();
        assert!(Pins::load(&dir, 1, 0.5).is_err());
        let mut full = bytes.clone();
        for i in 1..LIMIT {
            let mut row = bytes.clone();
            row[..32].copy_from_slice(&Sha256::digest(i.to_le_bytes()));
            let checksum = Sha256::digest(&row[..34]);
            row[34..].copy_from_slice(&checksum);
            full.extend_from_slice(&row);
        }
        fs::write(&path, full).unwrap();
        {
            let pins = Pins::load(&dir, 1, 1.0).unwrap();
            assert!(pins.pin("overflow").is_err());
            assert_eq!(pins.pin(session).unwrap(), first);
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
