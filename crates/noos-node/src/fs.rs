//! The few file operations the state in a node's data directory shares: opening a file
//! privately, clearing a leftover, and making a write survive a crash.

use std::{fs::File, path::Path};

use crate::{Error, Result};

/// Open a new file at `path` with mode `0600`, failing if it already exists.
///
/// Private before a single byte is written, because these files hold a node's secret key
/// and the list of nodes it trusts. `create_new` is what keeps a call that expects to be
/// first from overwriting something that is already there.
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

/// The same on Windows, where a file's access list says who may open it: one that lets in
/// the user this node runs as and nobody else, set as the file is created. See
/// [`crate::win`].
#[cfg(windows)]
pub(crate) fn create_private_file(path: &Path) -> Result<File> {
    noos_sys::windows::create_new(path).map_err(Error::Io)
}

/// Open the lock file at `path` to read and write, creating it if it is not there.
///
/// Created private on Windows, like everything else a node writes there; on Unix the data
/// directory's mode already keeps it to its owner.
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

/// Open the log at `path` to append to, creating it if it is not there, private on Windows
/// as [`open_lock_file`] is.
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

/// Open the file at `path` to append to, creating it with mode `0600` if it is not there, and
/// giving it that mode if it has another: for a file only the node's user may read or write, such
/// as the record of what members ran on the node.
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

/// The same on Windows, where a new file gets an access list that lets in this user only.
#[cfg(windows)]
pub(crate) fn open_private_append(path: &Path) -> Result<File> {
    noos_sys::windows::append(path).map_err(Error::Io)
}

/// Remove `path` if it is there.
///
/// For the files a node leaves behind when it was killed rather than shut down — a
/// socket with nothing listening on it, a half-written record waiting to be renamed —
/// where the leftover must not be mistaken for live state. An absent path is not a
/// failure: there is simply nothing to clear.
pub(crate) fn remove_if_present(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::Io(err)),
    }
}

/// Clear whatever was left at a socket path, if anything is.
#[cfg(unix)]
///
/// A node that was killed leaves its socket file behind, and anything else may be there
/// too: a regular file, or an empty directory. None of them is a node, so each is removed
/// like [`remove_if_present`] removes a file. A directory with something in it is the one
/// exception: what it holds is not this node's to delete, so it stays, and this fails with
/// the OS error that says why.
pub(crate) fn clear_socket_path(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir(path).map_err(Error::Io),
        Ok(_) => remove_if_present(path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::Io(err)),
    }
}

/// Sync the directory at `path`.
///
/// Syncing a file makes its contents survive a crash; the rename that moves a temp file
/// into place is a change to the *directory*, and without this the rename can be lost
/// even though the file's contents were synced.
#[cfg(unix)]
pub(crate) fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)
        .map_err(Error::Io)?
        .sync_all()
        .map_err(Error::Io)
}

#[cfg(not(unix))]
pub(crate) fn sync_dir(_path: &Path) -> Result<()> {
    // Opening a directory to sync it is not a thing here; renaming over a file is what
    // carries the change.
    Ok(())
}
