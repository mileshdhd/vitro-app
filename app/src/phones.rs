//! Only the interactive host owns these grants. The Windows service and
//! portable config exports must not inherit them.
use crate::config::{hex, unhex, Settings};
use crate::platform;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use vitro_core::hostsvc::DeviceTrust;

const MAX_DEVICES: usize = 8;
type Key = [u8; 65];

#[derive(Default)]
struct Grants {
    scope: String,
    keys: Vec<Key>,
}

pub struct Phones {
    file: PathBuf,
    state: Mutex<Grants>,
}

impl Phones {
    pub fn new(dir: &Path) -> Self {
        Self { file: dir.join("phones.v1"), state: Mutex::default() }
    }

    /// Called while the host has device access disabled. A newly generated
    /// password verifier (even for the same password) starts with no grants.
    pub fn bind(&self, s: &Settings) -> bool {
        let mut state = self.state.lock().unwrap();
        *state = Grants::default();
        let Some(access) = s.permanent_access() else { return false };
        if !platform::can_protect() || unhex::<16>(&s.owner).is_none() {
            return false;
        }
        state.scope = format!("vitro.phones.1/{}/{}/{}/{}", s.owner, hex(&access.salt), access.iters, hex(&access.pk));
        state.keys = self.read(&state.scope).unwrap_or_default();
        true
    }

    pub fn list(&self) -> Vec<Key> {
        self.state.lock().unwrap().keys.clone()
    }

    fn read(&self, scope: &str) -> Option<Vec<Key>> {
        if scope.is_empty() || fs::metadata(&self.file).ok()?.len() > 16384 {
            return None;
        }
        let clear = platform::unprotect(&fs::read_to_string(&self.file).ok()?)?;
        let mut lines = clear.lines();
        if lines.next()? != scope {
            return None;
        }
        let mut keys = Vec::new();
        for line in lines {
            let key = unhex::<65>(line)?;
            if keys.len() >= MAX_DEVICES || key[0] != 4 || keys.contains(&key) {
                return None;
            }
            keys.push(key);
        }
        Some(keys)
    }

    fn commit(&self, state: &mut Grants, keys: Vec<Key>) -> bool {
        if state.scope.is_empty() || keys.len() > MAX_DEVICES {
            return false;
        }
        let mut clear = state.scope.clone();
        for key in &keys {
            clear.push('\n');
            clear.push_str(&hex(key));
        }
        let Some(protected) = platform::protect(&clear) else { return false };
        let tmp = self.file.with_extension(format!("{}.tmp", std::process::id()));
        let Ok(mut file) = OpenOptions::new().create_new(true).write(true).open(&tmp) else { return false };
        let written = file.write_all(protected.as_bytes()).and_then(|_| file.sync_all());
        drop(file);
        if written.is_err() || fs::rename(&tmp, &self.file).is_err() {
            let _ = fs::remove_file(tmp);
            return false;
        }
        state.keys = keys;
        true
    }
}

impl DeviceTrust for Phones {
    fn trusted(&self, public: &Key) -> bool {
        let state = self.state.lock().unwrap();
        state.keys.contains(public) && self.read(&state.scope).is_some_and(|keys| keys.contains(public))
    }

    fn remember(&self, public: &Key) -> bool {
        let mut state = self.state.lock().unwrap();
        if public[0] != 4 || state.scope.is_empty() {
            return false;
        }
        let mut keys = self.read(&state.scope).unwrap_or_default();
        if !keys.contains(public) {
            keys.push(*public);
        }
        self.commit(&mut state, keys)
    }

    fn forget(&self, public: &Key) -> bool {
        let mut state = self.state.lock().unwrap();
        if !state.keys.contains(public) {
            return false;
        }
        let mut keys = self.read(&state.scope).unwrap_or_default();
        keys.retain(|k| k != public);
        self.commit(&mut state, keys)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn trust_is_local_persistent_revocable_and_bound_to_one_password() {
        let mut s = Settings::default();
        let dir = std::env::temp_dir().join(format!("vitro-test-phones-{}", s.owner));
        fs::create_dir(&dir).unwrap();
        let store = Phones::new(&dir);
        let key = [4u8; 65];
        assert!(!store.bind(&s));
        assert!(!store.remember(&key));
        s.set_permanent("Phone test passphrase");
        assert!(store.bind(&s));
        assert!(store.remember(&key) && store.remember(&key));
        assert_eq!(store.list(), vec![key]);
        assert!(!fs::read_to_string(&store.file).unwrap().contains(&hex(&key)));
        let reopened = Phones::new(&dir);
        assert!(reopened.bind(&s) && reopened.trusted(&key));
        assert!(reopened.forget(&key));
        assert!(!store.trusted(&key));
        assert!(store.bind(&s) && store.list().is_empty());
        assert!(store.remember(&key));
        let mut other = s.clone();
        other.owner = Settings::default().owner;
        assert!(store.bind(&other) && !store.trusted(&key));
        s.set_permanent("Replacement passphrase");
        assert!(store.bind(&s) && !store.trusted(&key));
        assert!(store.remember(&key));
        fs::write(&store.file, "invalid").unwrap();
        assert!(!store.trusted(&key));
        assert!(store.bind(&s) && store.list().is_empty());
        fs::remove_file(&store.file).unwrap();
        fs::remove_dir(&dir).unwrap();
    }
}
