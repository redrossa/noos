use std::{
    fmt::{self, Debug},
    fs::{File, TryLockError},
    io,
    path::PathBuf,
};

use crate::{Config, Error, Result, fs};

pub(crate) struct NodeLock {
    path: PathBuf,
    file: File,
}

impl Debug for NodeLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeLock")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl NodeLock {
    pub(crate) fn acquire(config: &Config) -> Result<NodeLock> {
        let path = config.lock_path();
        let file = fs::open_lock_file(&path)?;

        match file.try_lock() {
            Ok(()) => Ok(Self { path, file }),
            Err(TryLockError::WouldBlock) => Err(Error::AlreadyRunning {
                data_dir: config.data_dir.clone(),
            }),
            Err(TryLockError::Error(err)) => Err(err.into()),
        }
    }

    pub(crate) fn release(&self) -> io::Result<()> {
        self.file.unlock()
    }
}
