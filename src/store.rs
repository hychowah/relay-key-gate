//! The store: the one file that holds the real keys and the apps' passes.
//!
//! The installed store is [`PATH`]. Its folder `/var/lib/key-gate/` is
//! `root:key-gate` with mode 2750, so the setgid bit gives each new file the
//! group `key-gate`; `store.json` has mode 0640. Only root can write it, only
//! root and key-gate's user can read it, and the user's own programs cannot
//! open it. Those modes are the real boundary.
//!
//! The format, with no version field:
//!
//! ```json
//! {"keys": {"anthropic": "<key>"},
//!  "apps": {"example": {"service": "anthropic", "pass_sha256": "<hex>"}}}
//! ```
//!
//! - Passes are stored only as their SHA-256. A pass is `kg_` and 64 hex
//!   digits from 32 random bytes, and is shown once, by `add`.
//! - Every write replaces the file atomically: a temporary file in the same
//!   folder, written, synced and renamed over the old one. A reader sees the
//!   old store or the new one, never a mix, and no temporary file stays.
//! - The gateway reads the file on every request, so a change takes effect
//!   with no reload or restart. A missing file is an empty store.
//! - The writes check every value (app names, known services, keys), so
//!   readers trust the file.
//! - Errors never quote the file's content: a key could be in it.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::services::services;

/// Where the installed store lives.
pub const PATH: &str = "/var/lib/key-gate/store.json";

/// The store's content. It holds keys, so it has no `Debug`.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Store {
    keys: BTreeMap<String, String>,
    apps: BTreeMap<String, App>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct App {
    service: String,
    pass_sha256: String,
}

/// Why the store could not be read or changed. The texts never quote the
/// file's content.
#[derive(Debug, PartialEq, Eq)]
pub enum StoreError {
    /// The file exists but could not be read.
    Unreadable(ErrorKind),
    /// The file is not a valid store.
    Invalid { line: usize, column: usize },
    /// The new store could not be written.
    Unwritable(ErrorKind),
    /// An app name outside `[a-z0-9][a-z0-9-]{0,39}`.
    BadAppName,
    /// A service key-gate does not serve.
    UnknownService,
    /// A key that is empty or not printable ASCII without whitespace.
    BadKey,
    /// `add` for an app that already has a pass.
    AppExists,
    /// `cancel` for an app that has none.
    NoSuchApp,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Unreadable(kind) => write!(f, "cannot read the store ({kind})"),
            StoreError::Invalid { line, column } => {
                write!(f, "store is not valid JSON (line {line}, column {column})")
            }
            StoreError::Unwritable(kind) => write!(f, "cannot write the store ({kind})"),
            StoreError::BadAppName => write!(
                f,
                "an app name is 1 to 40 lowercase letters, digits and hyphens, not starting with a hyphen"
            ),
            StoreError::UnknownService => {
                let names: Vec<&str> = services().iter().map(|s| s.name).collect();
                write!(f, "unknown service; key-gate serves: {}", names.join(", "))
            }
            StoreError::BadKey => {
                write!(f, "a key is printable ASCII with no spaces, and not empty")
            }
            StoreError::AppExists => {
                write!(
                    f,
                    "that app already has a pass; cancel it first to replace it"
                )
            }
            StoreError::NoSuchApp => write!(f, "no app has that name"),
        }
    }
}

impl std::error::Error for StoreError {}

impl Store {
    /// The app and service the pass belongs to.
    pub fn app_for(&self, app_pass: &str) -> Option<(&str, &str)> {
        let hash = sha256_hex(app_pass);
        self.apps
            .iter()
            .find(|(_, app)| app.pass_sha256 == hash)
            .map(|(name, app)| (name.as_str(), app.service.as_str()))
    }

    /// The service's real key.
    pub fn key(&self, service: &str) -> Option<&str> {
        self.keys.get(service).map(String::as_str)
    }

    /// Each app's name and service, by name.
    pub fn apps(&self) -> impl Iterator<Item = (&str, &str)> {
        self.apps
            .iter()
            .map(|(name, app)| (name.as_str(), app.service.as_str()))
    }

    /// The services that have a key.
    pub fn services_with_key(&self) -> impl Iterator<Item = &str> {
        self.keys.keys().map(String::as_str)
    }
}

/// Reads the store. A missing file is an empty store.
pub fn read(path: &Path) -> Result<Store, StoreError> {
    let text = match fs::read(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Store::default()),
        Err(error) => return Err(StoreError::Unreadable(error.kind())),
    };
    serde_json::from_slice(&text).map_err(|error| StoreError::Invalid {
        line: error.line(),
        column: error.column(),
    })
}

/// Sets the service's real key, replacing any key it had.
pub fn set_key(path: &Path, service: &str, key: &str) -> Result<(), StoreError> {
    check_service(service)?;
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(StoreError::BadKey);
    }
    let mut store = read(path)?;
    store.keys.insert(service.to_string(), key.to_string());
    write(path, &store)
}

/// Gives a new app a pass for the service, and returns the pass. The store
/// keeps only its SHA-256, so this is the only time the pass exists in full.
pub fn add_app(path: &Path, app: &str, service: &str) -> Result<String, StoreError> {
    check_app_name(app)?;
    check_service(service)?;
    let mut store = read(path)?;
    if store.apps.contains_key(app) {
        return Err(StoreError::AppExists);
    }
    let pass = new_pass();
    let entry = App {
        service: service.to_string(),
        pass_sha256: sha256_hex(&pass),
    };
    store.apps.insert(app.to_string(), entry);
    write(path, &store)?;
    Ok(pass)
}

/// Cancels the app's pass. Other apps and the keys are unchanged.
pub fn cancel_app(path: &Path, app: &str) -> Result<(), StoreError> {
    let mut store = read(path)?;
    if store.apps.remove(app).is_none() {
        return Err(StoreError::NoSuchApp);
    }
    write(path, &store)
}

fn check_app_name(app: &str) -> Result<(), StoreError> {
    let bytes = app.as_bytes();
    let allowed = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-';
    let valid = (1..=40).contains(&bytes.len()) && bytes[0] != b'-' && bytes.iter().all(allowed);
    if valid {
        Ok(())
    } else {
        Err(StoreError::BadAppName)
    }
}

fn check_service(service: &str) -> Result<(), StoreError> {
    if services().iter().any(|s| s.name == service) {
        Ok(())
    } else {
        Err(StoreError::UnknownService)
    }
}

fn new_pass() -> String {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("key-gate: the system random source failed");
    format!("kg_{}", hex(&bytes))
}

fn sha256_hex(pass: &str) -> String {
    hex(digest(&SHA256, pass.as_bytes()).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Replaces the store file atomically, with mode 0640.
fn write(path: &Path, store: &Store) -> Result<(), StoreError> {
    let unwritable = |error: io::Error| StoreError::Unwritable(error.kind());
    let mut text = serde_json::to_vec_pretty(store).expect("key-gate: the store did not serialize");
    text.push(b'\n');
    let folder = path.parent().unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let temporary = folder.join(format!(".{name}.{}.tmp", std::process::id()));
    let written = write_new(&temporary, &text).and_then(|()| fs::rename(&temporary, path));
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(unwritable(error));
    }
    File::open(folder)
        .and_then(|f| f.sync_all())
        .map_err(unwritable)
}

fn write_new(path: &Path, text: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o640)
        .open(path)?;
    // The umask may have taken bits away; the gateway's group needs read.
    file.set_permissions(fs::Permissions::from_mode(0o640))?;
    file.write_all(text)?;
    file.sync_all()
}
