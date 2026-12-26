//! `zipthink init`: writes private settings once and never overwrites them.

use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
};

use zipthink_core::{RunId, config};

/// Why nothing was written.
#[derive(Debug)]
pub enum InitError {
    /// The target or its directory is not safe to use.
    Refused(&'static str),
    WriteFailed,
}

impl InitError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Refused(code) => code,
            Self::WriteFailed => "write_failed",
        }
    }
}

/// Whether the settings already exist. A symlink or a foreign file is refused.
fn existing(path: &Path) -> Result<bool, InitError> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_symlink() => Err(InitError::Refused("symlink")),
        Ok(m) if !m.is_file() => Err(InitError::Refused("not_a_file")),
        Ok(m) if !config::owned_by_current_user(&m) => Err(InitError::Refused("wrong_owner")),
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(InitError::WriteFailed),
    }
}

/// Creates the settings at the absolute `path`. `false` means a file was
/// already there and is unchanged.
pub fn init(path: &Path) -> Result<bool, InitError> {
    let directory = path.parent().ok_or(InitError::Refused("not_a_file"))?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(|_| InitError::WriteFailed)?;
    let metadata = fs::symlink_metadata(directory).map_err(|_| InitError::WriteFailed)?;
    if metadata.is_symlink() {
        return Err(InitError::Refused("symlink"));
    }
    if !config::owned_by_current_user(&metadata) {
        return Err(InitError::Refused("wrong_owner"));
    }
    if metadata.mode() & 0o002 != 0 {
        return Err(InitError::Refused("writable_by_others"));
    }
    if existing(path)? {
        return Ok(false);
    }

    let unique = RunId::generate().map_err(|_| InitError::WriteFailed)?;
    let temporary = directory.join(format!(".{unique}.tmp"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|_| InitError::WriteFailed)?;
    // A hard link appears complete or not at all, and never replaces a file.
    let installed = file
        .write_all(config::EXAMPLE_CONFIG.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::hard_link(&temporary, path));
    let _ = fs::remove_file(&temporary);
    match installed {
        Ok(()) => Ok(true),
        // Another run installed it first.
        Err(e) if e.kind() == ErrorKind::AlreadyExists && existing(path)? => Ok(false),
        Err(_) => Err(InitError::WriteFailed),
    }
}
