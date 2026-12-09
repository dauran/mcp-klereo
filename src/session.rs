//! Where the account's secrets live between two runs.
//!
//! Two things are kept:
//!
//! - the **credentials**: the account name and the SHA-1 of the password, which is what
//!   Klereo Connect's sign-in takes. The clear password is never stored. The hash is
//!   still enough to sign in: it is kept as carefully as a password;
//! - the **session token** (a JWT, valid for a week), so that a new process does not sign
//!   in again: fewer sign-ins, and the browser session is left alone.
//!
//! On macOS both are items of the login keychain (service `mcp-klereo`, accounts `login`
//! and `session`), reached through `/usr/bin/security`.
//!
//! With `KLEREO_LOGIN` + `KLEREO_PASSWORD` set, nothing is stored: the credentials come
//! from the environment and the token stays in memory.
//!
//! A host that embeds the library (an app) has no `/usr/bin/security`: it gives its own
//! [`SecretStore`], and the same two items are kept there in the same form.

use std::fmt;
use std::sync::{Arc, Mutex};

use crate::config::Config;
use crate::util::{b64url, b64url_decode, sha1_hex};

/// Keychain accounts of the two items (the service is `Config::keychain_service`).
const ACCOUNT_LOGIN: &str = "login";
const ACCOUNT_SESSION: &str = "session";

/// Prefix of the stored values: a version tag, and a guarantee that a value never starts
/// with `-` (base64url can), which `security` would read as an option.
const TAG: &str = "v1";

#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub login: String,
    /// Lowercase hex SHA-1 of the password.
    pub password_sha1: String,
}

// Never print the account name or the hash.
impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials").finish_non_exhaustive()
    }
}

impl Credentials {
    /// From what the user types: the password is hashed here and dropped.
    pub fn new(login: &str, password: &str) -> Self {
        Credentials {
            login: login.to_owned(),
            password_sha1: sha1_hex(password.as_bytes()),
        }
    }

    /// The keychain representation: only `[A-Za-z0-9._-]`.
    fn encode(&self) -> String {
        format!(
            "{TAG}.{}.{}",
            b64url(self.login.as_bytes()),
            self.password_sha1
        )
    }

    fn decode(text: &str) -> Option<Self> {
        let mut parts = text.trim().split('.');
        let (Some(TAG), Some(login), Some(hash), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        let login = String::from_utf8(b64url_decode(login)?).ok()?;
        let is_sha1 = hash.len() == 40
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        (!login.is_empty() && is_sha1).then(|| Credentials {
            login,
            password_sha1: hash.to_owned(),
        })
    }
}

/// `v1.<base64url(token)>`.
fn encode_token(token: &str) -> String {
    format!("{TAG}.{}", b64url(token.as_bytes()))
}

fn decode_token(text: &str) -> Option<String> {
    let mut parts = text.trim().split('.');
    let (Some(TAG), Some(token), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    String::from_utf8(b64url_decode(token)?)
        .ok()
        .filter(|t| !t.is_empty())
}

/// A secret store brought by the host that embeds the library, e.g. an app's own keychain
/// items. It keeps two small named values (`login` and `session`) between two runs.
///
/// The values are opaque ASCII (`[A-Za-z0-9._-]`). Both are secrets: the first is enough to
/// sign in, the second is a session token. Keep them where a password would be kept, and
/// out of logs and error messages.
pub trait SecretStore: Send + Sync {
    /// The value of `item`, `Ok(None)` when there is none.
    fn read(&self, item: &str) -> Result<Option<String>, String>;
    /// Create or replace `item`.
    fn write(&self, item: &str, value: &str) -> Result<(), String>;
    /// Remove `item`. Returns whether there was one.
    fn delete(&self, item: &str) -> Result<bool, String>;
}

/// What a `Store::Memory` holds. Shared (`Arc`) so that tests can stand for two processes
/// reading and writing the same keychain.
#[derive(Default)]
pub struct Mem {
    pub credentials: Option<Credentials>,
    pub token: Option<String>,
}

#[derive(Clone)]
pub enum Store {
    /// The macOS login keychain: survives restarts, shared between processes.
    Keychain { service: String },
    /// Credentials from the environment, token for the life of the process.
    Memory(Arc<Mutex<Mem>>),
    /// The embedding host's own secret store: survives restarts.
    Host(Arc<dyn SecretStore>),
}

impl Store {
    pub fn from_config(cfg: &Config) -> Result<Self, String> {
        match (&cfg.login, &cfg.password) {
            (Some(login), Some(password)) => {
                Ok(Store::memory(Some(Credentials::new(login, password))))
            }
            (None, Some(_)) => Err("KLEREO_PASSWORD needs KLEREO_LOGIN".into()),
            _ => {
                let service = &cfg.keychain_service;
                if service.is_empty()
                    || !service
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                    || service.starts_with('-')
                {
                    return Err(format!(
                        "keychain service '{service}': only letters, digits, '.', '_' and '-'"
                    ));
                }
                Ok(Store::Keychain {
                    service: service.clone(),
                })
            }
        }
    }

    pub fn memory(credentials: Option<Credentials>) -> Self {
        Store::Memory(Arc::new(Mutex::new(Mem {
            credentials,
            token: None,
        })))
    }

    /// A store kept by the host that embeds the library.
    pub fn host(store: Arc<dyn SecretStore>) -> Self {
        Store::Host(store)
    }

    /// Whether what is saved here outlives the process.
    pub fn persistent(&self) -> bool {
        matches!(self, Store::Keychain { .. } | Store::Host(_))
    }

    pub fn credentials(&self) -> Result<Credentials, String> {
        match self {
            Store::Keychain { service } => {
                let raw = keychain_read(service, ACCOUNT_LOGIN)?.ok_or_else(|| {
                    format!(
                        "no Klereo Connect account in the keychain (service '{service}'): run \
                         `mcp-klereo --login`"
                    )
                })?;
                Credentials::decode(&raw).ok_or_else(|| {
                    format!("keychain item '{service}' is not readable: run `mcp-klereo --login`")
                })
            }
            Store::Memory(mem) => lock(mem)
                .credentials
                .clone()
                .ok_or_else(|| "no credentials".to_owned()),
            Store::Host(host) => {
                let raw = host
                    .read(ACCOUNT_LOGIN)?
                    .ok_or("no Klereo Connect account is stored: sign in first")?;
                Credentials::decode(&raw).ok_or_else(|| {
                    "the stored Klereo Connect account is not readable: sign in again".to_owned()
                })
            }
        }
    }

    /// Store the credentials (replacing the previous ones) and read them back.
    pub fn save_credentials(&self, credentials: &Credentials) -> Result<(), String> {
        match self {
            Store::Keychain { service } => {
                keychain_write(service, ACCOUNT_LOGIN, &credentials.encode())?;
                if self.credentials().as_ref() == Ok(credentials) {
                    Ok(())
                } else {
                    Err("the keychain does not hold the credentials that were just written".into())
                }
            }
            Store::Memory(mem) => {
                lock(mem).credentials = Some(credentials.clone());
                Ok(())
            }
            Store::Host(host) => {
                host.write(ACCOUNT_LOGIN, &credentials.encode())?;
                if self.credentials().as_ref() == Ok(credentials) {
                    Ok(())
                } else {
                    Err("the store does not hold the credentials that were just written".into())
                }
            }
        }
    }

    /// The session token another run left, if any.
    pub fn token(&self) -> Result<Option<String>, String> {
        match self {
            Store::Keychain { service } => {
                Ok(keychain_read(service, ACCOUNT_SESSION)?.and_then(|raw| decode_token(&raw)))
            }
            Store::Memory(mem) => Ok(lock(mem).token.clone()),
            Store::Host(host) => Ok(host
                .read(ACCOUNT_SESSION)?
                .and_then(|raw| decode_token(&raw))),
        }
    }

    pub fn save_token(&self, token: &str) -> Result<(), String> {
        match self {
            Store::Keychain { service } => {
                keychain_write(service, ACCOUNT_SESSION, &encode_token(token))
            }
            Store::Memory(mem) => {
                lock(mem).token = Some(token.to_owned());
                Ok(())
            }
            Store::Host(host) => host.write(ACCOUNT_SESSION, &encode_token(token)),
        }
    }

    /// Drop a session token the server no longer accepts.
    pub fn forget_token(&self) -> Result<(), String> {
        match self {
            Store::Keychain { service } => keychain_delete(service, ACCOUNT_SESSION).map(|_| ()),
            Store::Memory(mem) => {
                lock(mem).token = None;
                Ok(())
            }
            Store::Host(host) => host.delete(ACCOUNT_SESSION).map(|_| ()),
        }
    }

    /// Forget everything (`--logout`). Returns whether something was stored.
    pub fn clear(&self) -> Result<bool, String> {
        match self {
            Store::Keychain { service } => {
                let a = keychain_delete(service, ACCOUNT_LOGIN)?;
                let b = keychain_delete(service, ACCOUNT_SESSION)?;
                Ok(a || b)
            }
            Store::Memory(mem) => {
                let mut mem = lock(mem);
                let had = mem.credentials.is_some() || mem.token.is_some();
                *mem = Mem::default();
                Ok(had)
            }
            Store::Host(host) => {
                let a = host.delete(ACCOUNT_LOGIN)?;
                let b = host.delete(ACCOUNT_SESSION)?;
                Ok(a || b)
            }
        }
    }
}

fn lock(mem: &Mutex<Mem>) -> std::sync::MutexGuard<'_, Mem> {
    mem.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(target_os = "macos")]
const SECURITY: &str = "/usr/bin/security";
/// Exit status of `security` when the item does not exist (`errSecItemNotFound`).
#[cfg(target_os = "macos")]
const NOT_FOUND: i32 = 44;

/// `Ok(None)` when the item does not exist.
#[cfg(target_os = "macos")]
fn keychain_read(service: &str, account: &str) -> Result<Option<String>, String> {
    let out = std::process::Command::new(SECURITY)
        .args(["find-generic-password", "-s", service, "-a", account, "-w"])
        .output()
        .map_err(|e| format!("cannot run {SECURITY}: {e}"))?;
    if out.status.code() == Some(NOT_FOUND) {
        return Ok(None);
    }
    if !out.status.success() {
        return Err(format!(
            "cannot read the keychain item '{service}' / '{account}' ({})",
            out.status
        ));
    }
    let value = String::from_utf8(out.stdout).map_err(|_| "keychain item is not UTF-8")?;
    Ok(Some(value.trim_end_matches(['\n', '\r']).to_owned()))
}

/// `security -i` reads its command from stdin, which keeps the value out of the process
/// list. The value needs no quoting (see `Credentials::encode` and `encode_token`).
#[cfg(target_os = "macos")]
fn keychain_write(service: &str, account: &str, value: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let interactive = Command::new(SECURITY)
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = interactive {
        if let Some(mut stdin) = child.stdin.take() {
            let command = format!("add-generic-password -U -s {service} -a {account} -w {value}\n");
            // A failure here shows up in the read-back below.
            let _ = stdin.write_all(command.as_bytes());
        }
        let _ = child.wait();
    }
    // The interactive mode reports nothing useful: read the item back.
    if keychain_read(service, account).ok().flatten().as_deref() == Some(value) {
        return Ok(());
    }
    // Fallback: the plain command line. The (encoded) value is visible in the process list
    // for a few milliseconds, on the user's own machine.
    let status = Command::new(SECURITY)
        .args([
            "add-generic-password",
            "-U",
            "-s",
            service,
            "-a",
            account,
            "-w",
            value,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("cannot run {SECURITY}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{SECURITY} add-generic-password failed ({status})"))
    }
}

/// Returns whether an item was deleted.
#[cfg(target_os = "macos")]
fn keychain_delete(service: &str, account: &str) -> Result<bool, String> {
    let status = std::process::Command::new(SECURITY)
        .args(["delete-generic-password", "-s", service, "-a", account])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("cannot run {SECURITY}: {e}"))?;
    match status.code() {
        Some(0) => Ok(true),
        Some(NOT_FOUND) => Ok(false),
        _ => Err(format!(
            "{SECURITY} delete-generic-password failed ({status})"
        )),
    }
}

#[cfg(not(target_os = "macos"))]
const NO_KEYCHAIN: &str = "the keychain is only available on macOS: set KLEREO_LOGIN and \
                           KLEREO_PASSWORD instead";

#[cfg(not(target_os = "macos"))]
fn keychain_read(_service: &str, _account: &str) -> Result<Option<String>, String> {
    Err(NO_KEYCHAIN.to_owned())
}

#[cfg(not(target_os = "macos"))]
fn keychain_write(_service: &str, _account: &str, _value: &str) -> Result<(), String> {
    Err(NO_KEYCHAIN.to_owned())
}

#[cfg(not(target_os = "macos"))]
fn keychain_delete(_service: &str, _account: &str) -> Result<bool, String> {
    Err(NO_KEYCHAIN.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn safe(value: &str) -> bool {
        !value.starts_with('-')
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    }

    #[test]
    fn credentials_hash_the_password_and_roundtrip() {
        for (login, password) in [("jane", "hunter2"), ("Jane Doe é", "p w\"'$`\\;|&é\n-x")] {
            let c = Credentials::new(login, password);
            assert_eq!(c.password_sha1.len(), 40);
            assert!(!c.password_sha1.contains(password));
            let encoded = c.encode();
            assert!(safe(&encoded), "{encoded}");
            assert_eq!(Credentials::decode(&encoded), Some(c));
        }
        assert_eq!(
            Credentials::new("jane", "abc").password_sha1,
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    }

    #[test]
    fn rejects_what_is_not_stored_credentials() {
        let hash = "a9993e364706816aba3e25717850c26c9cd0d89d";
        assert!(Credentials::decode(&format!("v1.amFuZQ.{hash}")).is_some());
        for bad in [
            String::new(),
            "v1.only-one-part".to_owned(),
            format!("v2.amFuZQ.{hash}"),
            format!("v1.amFuZQ.{hash}.extra"),
            format!("v1.!!.{hash}"),
            format!("v1..{hash}"),
            "v1.amFuZQ.not-a-hash".to_owned(),
            format!("v1.amFuZQ.{}", hash.to_uppercase()),
        ] {
            assert_eq!(Credentials::decode(&bad), None, "{bad}");
        }
    }

    #[test]
    fn session_tokens_roundtrip() {
        let token = "eyJhbGciOiJIUzI1NiJ9.eyJleHAiOjF9.c2ln-_x";
        let encoded = encode_token(token);
        assert!(safe(&encoded), "{encoded}");
        assert_eq!(decode_token(&encoded).as_deref(), Some(token));
        assert_eq!(decode_token("garbage"), None);
        assert_eq!(decode_token("v1."), None);
    }

    #[test]
    fn debug_is_silent() {
        let dbg = format!("{:?}", Credentials::new("jane", "hunter2"));
        assert!(!dbg.contains("jane") && !dbg.contains(&sha1_hex(b"hunter2")));
    }

    /// A host store as an app would give: named values in a map.
    #[derive(Default)]
    struct MapStore(Mutex<std::collections::BTreeMap<String, String>>);

    impl SecretStore for MapStore {
        fn read(&self, item: &str) -> Result<Option<String>, String> {
            Ok(self.0.lock().unwrap().get(item).cloned())
        }
        fn write(&self, item: &str, value: &str) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .insert(item.to_owned(), value.to_owned());
            Ok(())
        }
        fn delete(&self, item: &str) -> Result<bool, String> {
            Ok(self.0.lock().unwrap().remove(item).is_some())
        }
    }

    #[test]
    fn host_store_keeps_both_items_in_the_keychain_form() {
        let map = Arc::new(MapStore::default());
        let store = Store::host(map.clone());
        assert!(store.persistent());
        assert!(store.credentials().unwrap_err().contains("sign in first"));
        assert_eq!(store.token(), Ok(None));

        let creds = Credentials::new("jane", "hunter2");
        store.save_credentials(&creds).unwrap();
        store.save_token("a.b.c").unwrap();
        // Another process with the same host store finds both.
        let other = Store::host(map.clone());
        assert_eq!(other.credentials(), Ok(creds));
        assert_eq!(other.token().unwrap().as_deref(), Some("a.b.c"));
        // What the host is given never holds the clear password and is plain ASCII.
        for value in map.0.lock().unwrap().values() {
            assert!(safe(value) && !value.contains("hunter2"), "{value}");
        }

        store.forget_token().unwrap();
        assert_eq!(other.token(), Ok(None));
        assert_eq!(store.clear(), Ok(true));
        assert_eq!(store.clear(), Ok(false));
    }

    #[test]
    fn memory_store_is_shared_between_clones() {
        let a = Store::memory(Some(Credentials::new("jane", "hunter2")));
        let b = a.clone();
        assert!(!a.persistent());
        assert_eq!(a.token().unwrap(), None);
        b.save_token("t-1").unwrap();
        assert_eq!(a.token().unwrap().as_deref(), Some("t-1"));
        a.forget_token().unwrap();
        assert_eq!(b.token().unwrap(), None);
        assert!(a.clear().unwrap());
        assert!(b.credentials().is_err());
        assert!(!b.clear().unwrap());
    }

    #[test]
    fn config_picks_the_store() {
        let mut cfg = Config::from_env();
        cfg.login = Some("jane".into());
        cfg.password = Some("hunter2".into());
        assert!(!Store::from_config(&cfg).unwrap().persistent());
        cfg.login = None;
        assert!(Store::from_config(&cfg).is_err());
        cfg.password = None;
        cfg.keychain_service = "mcp-klereo".into();
        assert!(Store::from_config(&cfg).unwrap().persistent());
        cfg.keychain_service = "bad service".into();
        assert!(Store::from_config(&cfg).is_err());
        cfg.keychain_service = "-s".into();
        assert!(Store::from_config(&cfg).is_err());
    }
}
