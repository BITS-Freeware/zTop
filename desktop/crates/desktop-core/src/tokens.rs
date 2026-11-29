// SPDX-License-Identifier: MIT OR Apache-2.0
//! Where pairing tokens live. The app prefers the desktop's Secret
//! Service (GNOME Keyring, KWallet); [`FileTokenStore`] is the fallback
//! when none is running, one 0600 file per host in a 0700 directory.

use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::Arc;

/// A place to keep one bearer token per host record id.
pub trait TokenStore: Send + Sync {
    fn save(&self, id: &str, token: &str) -> Result<(), String>;
    /// The token for `id`, or `None` when the host was never paired.
    fn load(&self, id: &str) -> Option<String>;
    /// Removes a token; a missing one is not an error.
    fn delete(&self, id: &str);
    /// A short name for where tokens go, shown in the app's About.
    fn kind(&self) -> &'static str;
}

/// Tokens as private files under `dir/tokens/`.
#[derive(Debug, Clone)]
pub struct FileTokenStore {
    dir: PathBuf,
}

impl FileTokenStore {
    pub fn new(config_dir: &std::path::Path) -> Self {
        Self {
            dir: config_dir.join("tokens"),
        }
    }

    fn file(&self, id: &str) -> Option<PathBuf> {
        // Ids are hex the app minted; anything else is refused rather
        // than turned into a path.
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        Some(self.dir.join(id))
    }
}

impl TokenStore for FileTokenStore {
    fn save(&self, id: &str, token: &str) -> Result<(), String> {
        let file = self.file(id).ok_or("not a host id")?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .map_err(|e| e.to_string())?;
        // A fresh 0600 file renamed over the old one: writing in place
        // kept the mode of a file that already existed, however wide
        // (audit F-21).
        let temporary = self.dir.join(format!(".{id}.tmp-{}", std::process::id()));
        let _ = std::fs::remove_file(&temporary);
        let written = (|| {
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)?;
            out.write_all(token.as_bytes())?;
            out.sync_all()?;
            std::fs::rename(&temporary, &file)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        written.map_err(|e| e.to_string())
    }

    fn load(&self, id: &str) -> Option<String> {
        let text = std::fs::read_to_string(self.file(id)?).ok()?;
        let token = text.trim();
        (!token.is_empty()).then(|| token.to_string())
    }

    fn delete(&self, id: &str) {
        if let Some(file) = self.file(id) {
            let _ = std::fs::remove_file(file);
        }
    }

    fn kind(&self) -> &'static str {
        "a private file"
    }
}

/// The keyring in front, with the file store behind it. A launch where
/// the keyring did not answer in time kept its tokens in files, and a
/// later launch with the keyring found none of them and left the files
/// behind (audit F-15). Now a token found only in a file moves into the
/// keyring, and a removal clears both.
pub struct KeyringFirst {
    keyring: Arc<dyn TokenStore>,
    files: FileTokenStore,
}

impl KeyringFirst {
    pub fn new(keyring: Arc<dyn TokenStore>, files: FileTokenStore) -> Self {
        Self { keyring, files }
    }
}

impl TokenStore for KeyringFirst {
    fn save(&self, id: &str, token: &str) -> Result<(), String> {
        self.keyring.save(id, token)?;
        self.files.delete(id);
        Ok(())
    }

    fn load(&self, id: &str) -> Option<String> {
        if let Some(token) = self.keyring.load(id) {
            return Some(token);
        }
        let token = self.files.load(id)?;
        // Moved only once the keyring holds it; until then the file
        // stays, so a keyring that fails the save loses nothing.
        if self.keyring.save(id, &token).is_ok() {
            self.files.delete(id);
        }
        Some(token)
    }

    fn delete(&self, id: &str) {
        self.keyring.delete(id);
        self.files.delete(id);
    }

    fn kind(&self) -> &'static str {
        self.keyring.kind()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn file_tokens_round_trip_privately_and_refuse_odd_ids() {
        let dir = std::env::temp_dir().join(format!(
            "ztop-desktop-tokens-{}",
            crate::HostRecord::new("x", "x", 1, "").id
        ));
        let store = FileTokenStore::new(&dir);
        assert_eq!(store.load("00ab"), None);
        store.save("00ab", "token-one").unwrap();
        store.save("00ab", "token-two").unwrap();
        store.save("00cd", "token-b").unwrap();
        assert_eq!(store.load("00ab").as_deref(), Some("token-two"));
        assert_eq!(store.load("00cd").as_deref(), Some("token-b"));

        let file_mode = std::fs::metadata(dir.join("tokens/00ab"))
            .unwrap()
            .permissions()
            .mode();
        let dir_mode = std::fs::metadata(dir.join("tokens"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(file_mode & 0o777, 0o600);
        assert_eq!(dir_mode & 0o777, 0o700);

        assert!(store.save("../escape", "x").is_err());
        assert_eq!(store.load("../escape"), None);

        store.delete("00ab");
        store.delete("00ab");
        assert_eq!(store.load("00ab"), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An in-memory keyring for the tests; `broken` refuses saves.
    #[derive(Default)]
    struct FakeKeyring {
        items: std::sync::Mutex<std::collections::HashMap<String, String>>,
        broken: bool,
    }

    impl TokenStore for FakeKeyring {
        fn save(&self, id: &str, token: &str) -> Result<(), String> {
            if self.broken {
                return Err("the keyring is locked".to_string());
            }
            self.items
                .lock()
                .unwrap()
                .insert(id.to_string(), token.to_string());
            Ok(())
        }
        fn load(&self, id: &str) -> Option<String> {
            self.items.lock().unwrap().get(id).cloned()
        }
        fn delete(&self, id: &str) {
            self.items.lock().unwrap().remove(id);
        }
        fn kind(&self) -> &'static str {
            "a fake keyring"
        }
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "ztop-desktop-{tag}-{}",
            crate::HostRecord::new("x", "x", 1, "").id
        ))
    }

    /// Regression (audit F-15): a token saved to a file while the
    /// keyring was away was not found once the keyring was back, and
    /// its file stayed behind.
    #[test]
    fn a_file_token_moves_into_the_keyring() {
        let dir = scratch("migrate");
        let files = FileTokenStore::new(&dir);
        files.save("00ab", "token-from-a-file").unwrap();
        let keyring = Arc::new(FakeKeyring::default());
        let store = KeyringFirst::new(keyring.clone(), files.clone());
        assert_eq!(store.load("00ab").as_deref(), Some("token-from-a-file"));
        assert_eq!(keyring.load("00ab").as_deref(), Some("token-from-a-file"));
        assert_eq!(files.load("00ab"), None, "the file is gone once moved");
        assert!(!dir.join("tokens/00ab").exists());
        // A removal clears both stores.
        files.save("00cd", "stale").unwrap();
        keyring.save("00cd", "current").unwrap();
        store.delete("00cd");
        assert_eq!(keyring.load("00cd"), None);
        assert_eq!(files.load("00cd"), None);
        std::fs::remove_dir_all(dir).ok();
    }

    /// A keyring that refuses the save leaves the file where it is.
    #[test]
    fn a_failed_move_keeps_the_file() {
        let dir = scratch("keep");
        let files = FileTokenStore::new(&dir);
        files.save("00ab", "token").unwrap();
        let keyring = Arc::new(FakeKeyring {
            broken: true,
            ..FakeKeyring::default()
        });
        let store = KeyringFirst::new(keyring, files.clone());
        assert_eq!(store.load("00ab").as_deref(), Some("token"));
        assert_eq!(files.load("00ab").as_deref(), Some("token"));
        std::fs::remove_dir_all(dir).ok();
    }

    /// Regression (audit F-21): a token file that already existed with
    /// a wider mode kept it when a new token was saved into it.
    #[test]
    fn a_widened_token_file_is_made_private_again() {
        let dir = scratch("mode");
        let store = FileTokenStore::new(&dir);
        store.save("00ab", "one").unwrap();
        let file = dir.join("tokens/00ab");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        store.save("00ab", "two").unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(store.load("00ab").as_deref(), Some("two"));
        let leftovers = std::fs::read_dir(dir.join("tokens"))
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .is_ok_and(|e| e.file_name().to_string_lossy().contains("tmp-"))
            })
            .count();
        assert_eq!(leftovers, 0);
        std::fs::remove_dir_all(dir).ok();
    }
}
