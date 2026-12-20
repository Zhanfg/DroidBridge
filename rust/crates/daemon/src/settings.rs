//! The root edition's MCP listener settings. The daemon is their only writer; the frontend reads
//! and changes them through the frontend link. The files live in the daemon's root-only state
//! directory, so no App can read them.

use base64::Engine as _;
use contract::ErrorCode;
use domain::DomainError;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

const MCP_FILE: &str = "mcp.json";
const SCHEMA_VERSION: u32 = 1;
const TOKEN_BYTES: usize = 32;
const MAX_SETTINGS_BYTES: u64 = 4_096;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct McpSettings {
    schema_version: u32,
    pub(crate) enabled: bool,
    pub(crate) token: String,
}

#[derive(Clone)]
pub(crate) struct SettingsStore {
    base: PathBuf,
}

impl SettingsStore {
    pub(crate) fn new(base: PathBuf) -> Self {
        Self { base }
    }

    /// The committed MCP settings; a first read commits MCP disabled with a fresh token.
    pub(crate) fn mcp(&self) -> Result<McpSettings, DomainError> {
        match read_settings::<McpSettings>(&self.base.join(MCP_FILE))? {
            Some(settings)
                if settings.schema_version == SCHEMA_VERSION && valid_token(&settings.token) =>
            {
                Ok(settings)
            }
            Some(_) => Err(DomainError::new(
                ErrorCode::IoError,
                "MCP settings are invalid",
            )),
            None => {
                let settings = McpSettings {
                    schema_version: SCHEMA_VERSION,
                    enabled: false,
                    token: new_token()?,
                };
                self.commit_mcp(&settings)?;
                Ok(settings)
            }
        }
    }

    pub(crate) fn commit_mcp(&self, settings: &McpSettings) -> Result<(), DomainError> {
        write_settings(&self.base, MCP_FILE, settings)
    }
}

pub(crate) fn new_token() -> Result<String, DomainError> {
    let mut bytes = [0_u8; TOKEN_BYTES];
    fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|error| DomainError::os(ErrorCode::IoError, "cannot read random bytes", &error))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

fn valid_token(value: &str) -> bool {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value)
        .is_ok_and(|bytes| bytes.len() == TOKEN_BYTES)
}

fn read_settings<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, DomainError> {
    read_bounded(path, MAX_SETTINGS_BYTES)
}

fn read_bounded<T: for<'de> Deserialize<'de>>(
    path: &Path,
    bound: u64,
) -> Result<Option<T>, DomainError> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(DomainError::os(
                ErrorCode::IoError,
                "cannot open settings",
                &error,
            ));
        }
    };
    let mode = file
        .metadata()
        .map_err(|error| DomainError::os(ErrorCode::IoError, "cannot inspect settings", &error))?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        return Err(DomainError::new(
            ErrorCode::IoError,
            "settings are readable by others",
        ));
    }
    let mut bytes = Vec::new();
    file.take(bound + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| DomainError::os(ErrorCode::IoError, "cannot read settings", &error))?;
    if bytes.len() as u64 > bound {
        return Err(DomainError::new(
            ErrorCode::IoError,
            "settings exceed their bound",
        ));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| DomainError::new(ErrorCode::IoError, "settings are not valid JSON"))
}

fn write_settings<T: Serialize>(base: &Path, name: &str, value: &T) -> Result<(), DomainError> {
    let body = serde_json::to_vec(value)
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "settings encoding failed"))?;
    let temporary = base.join(format!(".{name}.tmp"));
    let written = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(&body)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, base.join(name)));
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(DomainError::os(
            ErrorCode::IoError,
            "cannot commit settings",
            &error,
        ));
    }
    sync_directory(base)
}

fn sync_directory(path: &Path) -> Result<(), DomainError> {
    fs::File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| {
            DomainError::os(ErrorCode::IoError, "cannot sync settings directory", &error)
        })
}

#[cfg(test)]
mod tests {
    use super::SettingsStore;
    use std::fs;

    fn store(label: &str) -> (SettingsStore, std::path::PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "droidbridge-settings-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        (SettingsStore::new(base.clone()), base)
    }

    #[test]
    fn a_first_read_commits_disabled_mcp_with_a_stable_token() {
        let (store, base) = store("mcp");
        let first = store.mcp().unwrap();
        assert!(!first.enabled);
        assert_eq!(first.token.len(), 43);
        assert_eq!(store.mcp().unwrap(), first);
        fs::remove_dir_all(base).unwrap();
    }
}
