//! The local socket between a node and the commands that talk to it, on each platform.
//!
//! On Unix it is a Unix domain socket, a file at [`Config::socket_path`]. Windows has named
//! pipes instead: `\\.\pipe\noos-<hash>`, which are not files in any folder and go away when
//! the last handle to them closes. Both carry the same frames, so the rest of the crate only
//! sees a stream for each end and a listener that hands out the server ends.
//!
//! [`Config::socket_path`]: crate::Config::socket_path

use std::path::Path;

use crate::Error;

#[cfg(unix)]
pub(crate) use unix::*;
#[cfg(windows)]
pub(crate) use windows::*;

/// The error for a socket nothing answers on.
fn not_running(socket: &Path) -> Error {
    Error::NodeNotRunning {
        socket: socket.to_owned(),
    }
}

#[cfg(unix)]
mod unix {
    use std::{io, os::unix::fs::FileTypeExt, path::Path};

    use tokio::net::{UnixListener, UnixStream};

    use super::not_running;
    use crate::{Error, Result, fs};

    /// A command's end of a connection to its node.
    pub(crate) type ClientStream = UnixStream;

    /// A node's end of a connection from a command.
    pub(crate) type ServerStream = UnixStream;

    /// Connect to the node on `socket`, or say no node is there.
    pub(crate) async fn connect(socket: &Path) -> Result<ClientStream> {
        UnixStream::connect(socket).await.map_err(|err| {
            if no_node_at(socket, &err) {
                return not_running(socket);
            }
            Error::Io(err)
        })
    }

    /// Whether a failed connect to `socket` means no node is there.
    ///
    /// No file, or a file with no node listening on it. A socket nothing listens on is refused
    /// everywhere, but what connecting to a file that is not a socket fails with depends on the
    /// platform: Linux refuses it too, while macOS says it is not a socket (`ENOTSOCK`). So
    /// rather than list every error, a path that holds anything other than a socket is no node,
    /// whatever the connect said.
    fn no_node_at(socket: &Path, err: &io::Error) -> bool {
        if matches!(
            err.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
        ) {
            return true;
        }

        // A path that cannot be read either way keeps the connect's own error.
        std::fs::metadata(socket).is_ok_and(|meta| !meta.file_type().is_socket())
    }

    /// Where a node accepts commands.
    pub(crate) struct Listener(UnixListener);

    impl Listener {
        /// Serve `socket`, clearing whatever a node that was killed left there first: a node
        /// only binds once it holds the data directory's lock, so nothing there is a node.
        pub(crate) fn bind(socket: &Path) -> Result<Listener> {
            fs::clear_socket_path(socket)?;
            UnixListener::bind(socket).map(Self).map_err(Error::Io)
        }

        /// The next command to connect.
        pub(crate) async fn accept(&mut self) -> io::Result<ServerStream> {
            self.0.accept().await.map(|(stream, _addr)| stream)
        }
    }

    /// Remove the socket file, once the node that served it has stopped.
    pub(crate) fn remove(socket: &Path) -> Result<()> {
        fs::remove_if_present(socket)
    }
}

#[cfg(windows)]
// Named pipes created with the node's own security attributes, through Windows' pipe
// functions, which tokio doesn't wrap.
#[allow(unsafe_code)]
mod windows {
    use std::{
        io,
        os::windows::io::AsRawHandle,
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };

    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

    use super::not_running;
    use crate::{Error, Result, win};

    /// A command's end of a connection to its node.
    pub(crate) type ClientStream = NamedPipeClient;

    /// A node's end of a connection from a command.
    pub(crate) type ServerStream = NamedPipeServer;

    /// How long a command waits for a pipe whose instances are all taken.
    ///
    /// A node makes a new instance as soon as a command connects to the one it was waiting
    /// on, so a busy pipe is a moment between the two. One that stays busy has no node
    /// waiting on it: one that is stopping, say.
    const BUSY_WAIT: Duration = Duration::from_secs(2);

    /// Connect to the node on the pipe `socket`, or say no node is there.
    ///
    /// No pipe of that name is no node. A pipe some other user owns is not this user's node,
    /// whatever it answers, so it is refused before anything is sent on it.
    pub(crate) async fn connect(socket: &Path) -> Result<ClientStream> {
        let deadline = Instant::now() + BUSY_WAIT;
        let client = loop {
            match ClientOptions::new().open(socket) {
                Ok(client) => break client,
                Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    if Instant::now() >= deadline {
                        return Err(not_running(socket));
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    return Err(not_running(socket));
                }
                Err(err) => return Err(Error::Io(err)),
            }
        };

        if !win::owned_by_this_user(client.as_raw_handle())? {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} belongs to another user", socket.display()),
            )));
        }
        Ok(client)
    }

    /// Where a node accepts commands: the instance of its pipe it is waiting on.
    pub(crate) struct Listener {
        name: PathBuf,
        /// Who may open the pipe: this user only.
        private: win::Private,
        next: NamedPipeServer,
    }

    impl Listener {
        /// Create the pipe `socket`.
        ///
        /// It must be new: a pipe of that name that is already there belongs to something
        /// else, since a node only gets here once it holds the data directory's lock, and a
        /// node closes its pipe before it lets go of the lock.
        pub(crate) fn bind(socket: &Path) -> Result<Listener> {
            let private = win::Private::object()?;
            let next = instance(&private, socket, true).map_err(|err| {
                Error::Io(io::Error::new(
                    err.kind(),
                    format!("could not create {}: {err}", socket.display()),
                ))
            })?;

            Ok(Listener {
                name: socket.to_owned(),
                private,
                next,
            })
        }

        /// The next command to connect, with a new instance waiting for the one after it.
        pub(crate) async fn accept(&mut self) -> io::Result<ServerStream> {
            self.next.connect().await?;
            let next = instance(&self.private, &self.name, false)?;
            Ok(std::mem::replace(&mut self.next, next))
        }
    }

    /// One instance of the pipe `name`, open to this user only and to nobody on another PC.
    fn instance(private: &win::Private, name: &Path, first: bool) -> io::Result<NamedPipeServer> {
        let mut attributes = private.attributes();
        // SAFETY: the attributes point at `private`'s descriptor, which outlives the call.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(name, win::raw(&mut attributes))
        }
    }

    /// Nothing to remove: a pipe goes away with the last handle to it.
    pub(crate) fn remove(_socket: &Path) -> Result<()> {
        Ok(())
    }
}
