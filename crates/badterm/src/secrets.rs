//! Passwords kept in the OS credential store (Keychain on macOS, Credential
//! Manager on Windows, the Secret Service on Linux) instead of the directory
//! file. Where no store is available, passwords stay in the file as before.

use badterm_core::{Directory, Entry};

const SERVICE: &str = "BadTerm BBS client";

/// Somewhere to keep passwords; [`Keychain`] in the app, an in-memory map in
/// tests.
pub trait Store {
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, password: &str) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// The OS credential store.
pub struct Keychain;

impl Keychain {
    fn entry(account: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(SERVICE, account).map_err(|e| e.to_string())
    }
}

impl Store for Keychain {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        match Self::entry(account)?.get_password() {
            Ok(p) => Ok(Some(p)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn set(&self, account: &str, password: &str) -> Result<(), String> {
        Self::entry(account)?.set_password(password).map_err(|e| e.to_string())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        match Self::entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Whether the store is there to keep passwords in: asked for one that is
/// not there, it answers, or says why it cannot.
pub fn available(store: &dyn Store) -> Result<(), String> {
    store.get("BadTerm: is the keychain there?").map(|_| ())
}

/// The credential name for an entry, e.g. `guest@ssh://bbs.example.com:22`.
pub fn account(e: &Entry) -> String {
    format!("{}@{}", e.username, e.system_id())
}

/// And for its system password: `system:guest@ssh://bbs.example.com:22`.
pub fn system_account(e: &Entry) -> String {
    format!("system:{}", account(e))
}

/// The entry's password: from the file, or else from the store.
pub fn password(e: &Entry, store: &dyn Store) -> Result<String, String> {
    if !e.password.is_empty() || !e.keychain {
        return Ok(e.password.clone());
    }
    Ok(store.get(&account(e))?.unwrap_or_default())
}

/// The entry's system password, the same way.
pub fn system_password(e: &Entry, store: &dyn Store) -> Result<String, String> {
    if !e.system_password.is_empty() || !e.system_keychain {
        return Ok(e.system_password.clone());
    }
    Ok(store.get(&system_account(e))?.unwrap_or_default())
}

/// The entry with both its passwords in it, from wherever they are.
pub fn with_passwords(e: &Entry, store: &dyn Store) -> Result<Entry, String> {
    let mut e = e.clone();
    e.password = password(&e, store)?;
    e.system_password = system_password(&e, store)?;
    (e.keychain, e.system_keychain) = (false, false);
    Ok(e)
}

/// Move passwords held in the file into the store. On failure the rest stay
/// in the file, and the store's error is returned.
pub fn migrate(dir: &mut Directory, store: &dyn Store) -> Result<(), String> {
    for e in &mut dir.entries {
        if !e.password.is_empty() {
            store.set(&account(e), &e.password)?;
            e.password.clear();
            e.keychain = true;
        }
        if !e.system_password.is_empty() {
            store.set(&system_account(e), &e.system_password)?;
            e.system_password.clear();
            e.system_keychain = true;
        }
    }
    Ok(())
}

/// Remove an entry's stored passwords, if it has some and no other entry of
/// `dir` has them too: two entries for one account on one board (for two
/// emulations, say) share them.
pub fn forget(e: &Entry, dir: &Directory, store: &dyn Store) {
    // (`dir` may still have the entry itself, as it was.)
    let others = || dir.entries.iter().filter(|x| x.id != e.id);
    let mut gone = Vec::new();
    if e.keychain && !others().any(|x| x.keychain && account(x) == account(e)) {
        gone.push(account(e));
    }
    if e.system_keychain && !others().any(|x| x.system_keychain && system_account(x) == system_account(e)) {
        gone.push(system_account(e));
    }
    for account in gone {
        if let Err(err) = store.delete(&account) {
            log::warn!("removing a password for {} from the keychain: {err}", e.name);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;

    /// An in-memory store; `broken` makes every call fail.
    #[derive(Default)]
    pub struct Memory {
        pub map: RefCell<HashMap<String, String>>,
        pub broken: bool,
    }

    impl Store for Memory {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            if self.broken {
                return Err("no keychain".into());
            }
            Ok(self.map.borrow().get(account).cloned())
        }

        fn set(&self, account: &str, password: &str) -> Result<(), String> {
            if self.broken {
                return Err("no keychain".into());
            }
            self.map.borrow_mut().insert(account.into(), password.into());
            Ok(())
        }

        fn delete(&self, account: &str) -> Result<(), String> {
            if self.broken {
                return Err("no keychain".into());
            }
            self.map.borrow_mut().remove(account);
            Ok(())
        }
    }

    fn ssh(user: &str, password: &str) -> Entry {
        let mut e = Entry::from_address(&format!("ssh://{user}@bbs.example.com")).unwrap();
        e.password = password.into();
        e
    }

    #[test]
    fn passwords_move_into_the_store() {
        let store = Memory::default();
        let mut dir = Directory { entries: vec![ssh("guest", "pw"), ssh("other", "")], ..Directory::default() };
        migrate(&mut dir, &store).unwrap();
        let e = &dir.entries[0];
        assert!(e.password.is_empty() && e.keychain);
        assert_eq!(store.map.borrow()["guest@ssh://bbs.example.com:22"], "pw");
        assert_eq!(password(e, &store).unwrap(), "pw");
        // An entry without a password is left alone.
        assert!(!dir.entries[1].keychain);
        assert_eq!(password(&dir.entries[1], &store).unwrap(), "");

        forget(e, &Directory::default(), &store);
        assert!(store.map.borrow().is_empty());
    }

    /// Two entries for one account on one board (two emulations, say):
    /// removing one leaves the other its passwords.
    #[test]
    fn a_shared_password_stays_while_another_entry_has_it() {
        let store = Memory::default();
        let mut one = ssh("guest", "pw");
        one.system_password = "sys".into();
        let two = Entry { id: "2".into(), encoding: badterm_core::Encoding::Utf8, ..one.clone() };
        let mut dir = Directory { entries: vec![Entry { id: "1".into(), ..one }, two], ..Directory::default() };
        migrate(&mut dir, &store).unwrap();
        let gone = dir.entries.remove(0);
        forget(&gone, &dir, &store);
        let left = &dir.entries[0];
        assert_eq!(
            (password(left, &store).unwrap().as_str(), system_password(left, &store).unwrap().as_str()),
            ("pw", "sys")
        );
        // The last one takes them with it.
        let gone = dir.entries.remove(0);
        forget(&gone, &dir, &store);
        assert!(store.map.borrow().is_empty());
    }

    /// Against the real credential store, so ignored by default; CI runs it
    /// on Windows and macOS (`cargo test -p badterm keychain -- --ignored`).
    #[test]
    #[ignore]
    fn keychain_round_trip() {
        let account = format!("ci-{}@telnet://keychain.test:23", std::process::id());
        let store = Keychain;
        store
            .set(&account, "secret")
            .unwrap_or_else(|e| panic!("no credential store ({e}): {:?}", keyring::Entry::store_status()));
        assert_eq!(store.get(&account).unwrap().as_deref(), Some("secret"));
        store.delete(&account).unwrap();
        assert_eq!(store.get(&account).unwrap(), None);
    }

    #[test]
    fn without_a_store_passwords_stay_in_the_file() {
        let store = Memory { broken: true, ..Memory::default() };
        let mut dir = Directory { entries: vec![ssh("guest", "pw")], ..Directory::default() };
        assert!(migrate(&mut dir, &store).is_err());
        assert_eq!(dir.entries[0].password, "pw");
        assert!(!dir.entries[0].keychain);
        // Reading never needs the store then.
        assert_eq!(password(&dir.entries[0], &store).unwrap(), "pw");
    }
}
