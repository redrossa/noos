//! The lock that makes "one node per data directory" true.
//!
//! Two `noos invite` runs at the same moment would otherwise both find no node and
//! start two daemons sharing one secret key and one socket. The first to take this lock
//! gets the directory; the second reports
//! [`Error::AlreadyRunning`](crate::Error::AlreadyRunning).

use std::{
    fmt::{self, Debug},
    fs::{File, OpenOptions, TryLockError},
    io,
    path::PathBuf,
};

use crate::{Config, Error, Result};

/// The exclusive lock on a data directory, held for as long as its node runs.
///
/// This is an advisory lock on `<data_dir>/node.lock`, held by the open file: it is
/// released by [`release`](Self::release), when this value is dropped, and when the
/// process exits. A node that is killed therefore leaves no lock behind, which is why a
/// socket file that exists while this lock is free is a *stale* socket rather than a
/// node that is running.
pub(crate) struct NodeLock {
    /// The lock file, for error messages and [`Debug`].
    path: PathBuf,
    file: File,
}

/// Names the lock file instead of printing a file descriptor.
impl Debug for NodeLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeLock")
            .field("path", &self.path)
            .finish()
    }
}

impl NodeLock {
    /// Take the lock for `config`'s data directory, which must exist.
    ///
    /// Fails with [`Error::AlreadyRunning`] when another node holds it.
    ///
    /// [`Error::AlreadyRunning`]: crate::Error::AlreadyRunning
    pub(crate) fn acquire(config: &Config) -> Result<NodeLock> {
        let path = config.lock_path();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;

        match file.try_lock() {
            Ok(()) => Ok(Self { path, file }),
            // A held lock answers "would block"; any other error is the platform's
            // own problem with locking, not a competing node.
            Err(TryLockError::WouldBlock) => Err(Error::AlreadyRunning {
                data_dir: config.data_dir.clone(),
            }),
            Err(TryLockError::Error(err)) => Err(err.into()),
        }
    }

    /// Give the directory back, so another node can take it.
    ///
    /// Dropping this value releases the lock too; calling this is how
    /// [`Node::shutdown`](crate::Node::shutdown) says so out loud rather than by
    /// going out of scope.
    pub(crate) fn release(&self) -> io::Result<()> {
        self.file.unlock()
    }
}
