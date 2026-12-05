//! How a member runs a command on another node.

use std::io;

use tokio::io::{ReadHalf, WriteHalf};

use crate::{Error, Result, local::ClientStream};

/// What a command run on a member does, as [`RunOutput::next`] reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEvent {
    /// Bytes the command wrote to its standard output.
    Stdout(Vec<u8>),
    /// Bytes the command wrote to its standard error.
    Stderr(Vec<u8>),
    /// The command ended with this exit code, after every byte it wrote was reported. On Linux
    /// and macOS, a command ended by signal `N` ends with 128 + `N`.
    Exited(i32),
    /// The connection to the member was lost before the command ended, and the member stops it.
    Lost,
}

/// The half of a run that sends the command its standard input. Dropping it, with its
/// [`RunOutput`], stops the command.
#[derive(Debug)]
pub struct RunInput {
    _writer: WriteHalf<ClientStream>,
}

/// The half of a run that reports what the command does.
#[derive(Debug)]
pub struct RunOutput {
    _reader: ReadHalf<ClientStream>,
}

impl RunInput {
    /// Send `bytes` to the command's standard input.
    pub async fn stdin(&mut self, _bytes: &[u8]) -> Result<()> {
        Err(not_yet())
    }

    /// Close the command's standard input.
    pub async fn end_stdin(&mut self) -> Result<()> {
        Err(not_yet())
    }
}

impl RunOutput {
    /// What the command did next.
    pub async fn next(&mut self) -> Result<RunEvent> {
        Err(not_yet())
    }
}

pub(crate) fn not_yet() -> Error {
    Error::Io(io::Error::other("noos run is not implemented yet"))
}
