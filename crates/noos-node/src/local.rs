use std::path::Path;

use crate::{Error, Result};

#[cfg(unix)]
pub(crate) use unix::*;
#[cfg(windows)]
pub(crate) use windows::*;

pub(crate) fn remove(socket: &Path) -> Result<()> {
    if cfg!(windows) {
        return Ok(());
    }
    crate::fs::remove_if_present(socket)
}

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

    pub(crate) type ClientStream = UnixStream;

    pub(crate) type ServerStream = UnixStream;

    pub(crate) async fn connect(socket: &Path) -> Result<ClientStream> {
        UnixStream::connect(socket).await.map_err(|err| {
            if no_node_at(socket, &err) {
                return not_running(socket);
            }
            Error::Io(err)
        })
    }

    fn no_node_at(socket: &Path, err: &io::Error) -> bool {
        if matches!(
            err.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
        ) {
            return true;
        }

        std::fs::metadata(socket).is_ok_and(|meta| !meta.file_type().is_socket())
    }

    pub(crate) struct Listener(UnixListener);

    impl Listener {
        pub(crate) fn bind(socket: &Path) -> Result<Listener> {
            fs::clear_socket_path(socket)?;
            UnixListener::bind(socket).map(Self).map_err(Error::Io)
        }

        pub(crate) async fn accept(&mut self) -> io::Result<ServerStream> {
            self.0.accept().await.map(|(stream, _addr)| stream)
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::{
        io,
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };

    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer};
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

    use noos_sys::windows::{Private, owned_by_this_user};

    use super::not_running;
    use crate::{Error, Result};

    pub(crate) type ClientStream = NamedPipeClient;

    pub(crate) type ServerStream = NamedPipeServer;

    const BUSY_WAIT: Duration = Duration::from_secs(2);

    pub(crate) async fn connect(socket: &Path) -> Result<ClientStream> {
        let deadline = Instant::now() + BUSY_WAIT;
        let client = loop {
            match ClientOptions::new().open(socket) {
                Ok(client) => break client,
                Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY.cast_signed()) => {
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

        if !owned_by_this_user(&client)? {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} belongs to another user", socket.display()),
            )));
        }
        Ok(client)
    }

    pub(crate) struct Listener {
        name: PathBuf,
        private: Private,
        next: NamedPipeServer,
    }

    impl Listener {
        pub(crate) fn bind(socket: &Path) -> Result<Listener> {
            let private = Private::object()?;
            let next = private.pipe_instance(socket, true).map_err(|err| {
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

        pub(crate) async fn accept(&mut self) -> io::Result<ServerStream> {
            self.next.connect().await?;
            let next = self.private.pipe_instance(&self.name, false)?;
            Ok(std::mem::replace(&mut self.next, next))
        }
    }
}
