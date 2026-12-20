use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Serialize, de::DeserializeOwned};

use crate::{Error, Result};

#[cfg(unix)]
pub(crate) fn create_private_file(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(Error::Io)
}

#[cfg(windows)]
pub(crate) fn create_private_file(path: &Path) -> Result<File> {
    noos_sys::windows::create_new(path).map_err(Error::Io)
}

#[cfg(unix)]
pub(crate) fn open_lock_file(path: &Path) -> Result<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(Error::Io)
}

#[cfg(windows)]
pub(crate) fn open_lock_file(path: &Path) -> Result<File> {
    noos_sys::windows::open_or_create(path).map_err(Error::Io)
}

#[cfg(unix)]
pub(crate) fn open_log(path: &Path) -> Result<File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(Error::Io)
}

#[cfg(windows)]
pub(crate) fn open_log(path: &Path) -> Result<File> {
    noos_sys::windows::append(path).map_err(Error::Io)
}

#[cfg(unix)]
pub(crate) fn open_private_append(path: &Path) -> Result<File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .map_err(Error::Io)?;
    let mode = file.metadata().map_err(Error::Io)?.permissions().mode();
    if mode & 0o777 != 0o600 {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(Error::Io)?;
    }
    Ok(file)
}

#[cfg(windows)]
pub(crate) fn open_private_append(path: &Path) -> Result<File> {
    noos_sys::windows::append(path).map_err(Error::Io)
}

fn absent_is_fine(result: std::io::Result<()>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::Io(err)),
    }
}

pub(crate) fn remove_if_present(path: &Path) -> Result<()> {
    absent_is_fine(std::fs::remove_file(path))
}

#[cfg(unix)]
pub(crate) fn clear_socket_path(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir(path).map_err(Error::Io),
        Ok(_) => remove_if_present(path),
        Err(err) => absent_is_fine(Err(err)),
    }
}

pub(crate) fn sync_dir(path: &Path) -> Result<()> {
    if cfg!(not(unix)) {
        return Ok(());
    }
    File::open(path)
        .map_err(Error::Io)?
        .sync_all()
        .map_err(Error::Io)
}

pub(crate) fn temp_path(path: &Path) -> PathBuf {
    path.with_extension("json.tmp")
}

pub(crate) fn remove_synced(path: &Path) -> Result<()> {
    remove_if_present(path)?;
    if let Some(dir) = path.parent() {
        sync_dir(dir)?;
    }
    Ok(())
}

pub(crate) fn unreadable(path: &Path, why: impl std::fmt::Display) -> Error {
    Error::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("{} could not be read: {why}", path.display()),
    ))
}

pub(crate) fn read_if_present(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(Error::Io(err)),
    }
}

pub(crate) fn read_known_json<T: DeserializeOwned>(
    path: &Path,
    known: u32,
    version: impl FnOnce(&T) -> u32,
) -> Result<Option<T>> {
    let Some(text) = read_if_present(path)? else {
        return Ok(None);
    };
    let stored: T = serde_json::from_str(&text).map_err(|err| unreadable(path, err))?;
    let found = version(&stored);
    if found != known {
        return Err(unreadable(
            path,
            format!("version {found} is not one this build knows"),
        ));
    }
    Ok(Some(stored))
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|err| {
        Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} could not be encoded: {err}", path.display()),
        ))
    })?;

    let temp = temp_path(path);
    remove_if_present(&temp)?;
    let mut file = create_private_file(&temp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);

    std::fs::rename(&temp, path)?;
    if let Some(dir) = path.parent() {
        sync_dir(dir)?;
    }

    Ok(())
}
