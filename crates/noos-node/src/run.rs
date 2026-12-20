use std::{
    collections::VecDeque,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use iroh::{
    EndpointAddr,
    endpoint::{Connection, ConnectionError, RecvStream, SendStream, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf},
    process::{Child, Command},
    sync::{Mutex, Semaphore, mpsc},
    time::{Instant, timeout, timeout_at},
};

use crate::{
    Error, NetworkId, NodeId, Result,
    accept_runs::AcceptRuns,
    folder::{self, Copy, Ignore, Item, Manifest},
    frame, key_exchange,
    local::{ClientStream, ServerStream},
    network_store::NetworkStore,
    protocol::{self, Failure},
    remote,
    runs_log::{RunId, RunsLog},
};

pub(crate) const RUN_ALPN: &[u8] = b"noos/run/1";

const RUN_DIAL_LIMIT: Duration = Duration::from_secs(5);

const START_LIMIT: Duration = Duration::from_secs(10);

const HANG_UP_WAIT: Duration = Duration::from_secs(10);

const REASON_WAIT: Duration = Duration::from_secs(1);

const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

const CLOSE_DONE: VarInt = VarInt::from_u32(0);

const CLOSE_STOPPED: VarInt = VarInt::from_u32(2);

const STDOUT: u8 = 1;

const STDERR: u8 = 2;

const STOP: u8 = 3;

const CHUNK: usize = 32 * 1024;

const STDIN_CREDIT: u32 = 256 * 1024;

#[derive(Debug, Serialize, Deserialize)]
enum RunMessage {
    Start {
        network: [u8; NetworkId::LEN],
        command: Vec<Vec<u8>>,
    },
    Started,
    NotAllowed,
    CouldNotStart,
    Ended {
        code: i32,
    },
    StartHere {
        network: [u8; NetworkId::LEN],
        command: Vec<Vec<u8>>,
        ignore: Vec<u8>,
    },
    Ready,
    StartedHere {
        run: [u8; 8],
    },
    Item(Item),
}

#[derive(Debug, Clone)]
pub(crate) struct RunHandler {
    network: Arc<NetworkStore>,
    accept: Arc<AcceptRuns>,
    log: Arc<RunsLog>,
    copies: PathBuf,
}

impl RunHandler {
    pub(crate) fn new(
        network: Arc<NetworkStore>,
        accept: Arc<AcceptRuns>,
        log: Arc<RunsLog>,
        copies: PathBuf,
    ) -> Self {
        Self {
            network,
            accept,
            log,
            copies,
        }
    }
}

impl ProtocolHandler for RunHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = NodeId::from(connection.remote_id());

        if self.network.membership(remote).is_none() {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        }

        let started = timeout(START_LIMIT, async {
            let (send, mut recv) = connection.accept_bi().await.ok()?;
            let message = frame::recv(&mut recv).await.ok()??;
            Some((send, recv, message))
        })
        .await;
        let (mut send, mut recv, network, command, here) = match started {
            Ok(Some((send, recv, RunMessage::Start { network, command }))) => {
                (send, recv, network, command, None)
            }
            Ok(Some((
                send,
                recv,
                RunMessage::StartHere {
                    network,
                    command,
                    ignore,
                },
            ))) => (send, recv, network, command, Some(ignore)),
            _ => {
                connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
                return Ok(());
            }
        };
        let same_network = self.network.network_id() == Some(NetworkId::from_bytes(network));
        if !same_network || self.network.membership(remote).is_none() {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        }

        if !self.accept.allows(remote) {
            let _ = self.log.refused(remote, &command);
            answer(&connection, send, RunMessage::NotAllowed).await;
            return Ok(());
        }

        let run = RunId::generate();
        let copy = match here {
            None => None,
            Some(ignore) => {
                if frame::send(&mut send, &RunMessage::Ready).await.is_err() {
                    return Ok(());
                }
                let root = self.copies.join(run.to_string());
                match receive_copy(&mut recv, root, &ignore).await {
                    Received::Copy(copy) => Some(*copy),
                    Received::Failed => {
                        answer(&connection, send, RunMessage::CouldNotStart).await;
                        return Ok(());
                    }
                    Received::Lost => return Ok(()),
                }
            }
        };

        let Ok(start_line) = self.log.open_for_start() else {
            answer(&connection, send, RunMessage::CouldNotStart).await;
            return Ok(());
        };
        let Some(child) = start(&command, copy.as_ref().map(Copy::root)) else {
            answer(&connection, send, RunMessage::CouldNotStart).await;
            return Ok(());
        };
        let in_copy = copy.is_some();
        let mut child = Running::new(child, copy);
        if start_line.started(remote, run, &command).is_err() {
            child.stop().await;
            answer(&connection, send, RunMessage::CouldNotStart).await;
            return Ok(());
        }
        child.record(Arc::clone(&self.log), remote, run);

        let started = if in_copy {
            RunMessage::StartedHere {
                run: run.to_bytes(),
            }
        } else {
            RunMessage::Started
        };
        serve(&connection, &mut child, send, recv, started).await;
        Ok(())
    }
}

async fn answer(connection: &Connection, mut send: SendStream, message: RunMessage) {
    let _ = frame::send(&mut send, &message).await;
    let _ = send.finish();
    let _ = timeout(HANG_UP_WAIT, connection.closed()).await;
}

enum Received {
    Copy(Box<Copy>),
    Failed,
    Lost,
}

async fn receive_copy(recv: &mut RecvStream, root: PathBuf, ignore: &[u8]) -> Received {
    let mut copy = Copy::create(root, ignore).ok();
    loop {
        let Ok(Some(RunMessage::Item(item))) = frame::recv(recv).await else {
            return Received::Lost;
        };
        let done = matches!(item, Item::Done);
        if let Some(writing) = &mut copy
            && writing.receive(item).is_err()
        {
            copy = None;
        }
        if done {
            return copy.map_or(Received::Failed, |copy| Received::Copy(Box::new(copy)));
        }
    }
}

pub(crate) fn start(command: &[Vec<u8>], dir: Option<&Path>) -> Option<Child> {
    let (program, args) = command.split_first()?;

    let mut started = Command::new(os_string(program));
    started
        .args(args.iter().map(|arg| os_string(arg)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = dir {
        started.current_dir(dir);
    } else if let Some(home) = std::env::home_dir() {
        started.current_dir(home);
    }
    #[cfg(unix)]
    started.process_group(0);
    #[cfg(windows)]
    started.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);

    started.spawn().ok()
}

fn os_string(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(bytes.to_vec())
    }
    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

pub(crate) struct Running {
    pub(crate) child: Child,
    record: Option<Record>,
    copy: Option<Copy>,
}

struct Record {
    log: Arc<RunsLog>,
    node: NodeId,
    run: RunId,
}

const COPY_EXIT_WAIT: Duration = Duration::from_secs(2);

const KILLED: i32 = if cfg!(windows) { 1 } else { 137 };

impl Running {
    pub(crate) fn new(child: Child, copy: Option<Copy>) -> Self {
        Self {
            child,
            record: None,
            copy,
        }
    }

    fn record(&mut self, log: Arc<RunsLog>, node: NodeId, run: RunId) {
        self.record = Some(Record { log, node, run });
    }

    fn ended(&mut self, code: i32) {
        if let Some(Record { log, node, run }) = self.record.take() {
            let _ = log.ended(node, run, code);
        }
    }

    async fn stop(&mut self) -> i32 {
        self.kill();
        let code = match self.child.wait().await {
            Ok(status) => exit_code(status),
            Err(_) => KILLED,
        };
        self.ended(code);
        code
    }

    fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self
            .child
            .id()
            .and_then(|pid| rustix::process::Pid::from_raw(pid.cast_signed()))
        {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        let _ = self.child.start_kill();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let code = if let Ok(Some(status)) = self.child.try_wait() {
            exit_code(status)
        } else {
            self.kill();
            KILLED
        };
        self.ended(code);
        if self.copy.is_some() {
            let deadline = std::time::Instant::now() + COPY_EXIT_WAIT;
            while matches!(self.child.try_wait(), Ok(None)) && std::time::Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

pub(crate) fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    status.code().unwrap_or(-1)
}

async fn serve(
    connection: &Connection,
    child: &mut Running,
    mut send: SendStream,
    mut recv: RecvStream,
    started: RunMessage,
) {
    if frame::send(&mut send, &started).await.is_err() {
        child.stop().await;
        return;
    }

    let stdin = child.child.stdin.take();
    let stdout = child.child.stdout.take();
    let stderr = child.child.stderr.take();

    let feeding = tokio::spawn(async move {
        if let Some(mut stdin) = stdin {
            copy(&mut recv, &mut stdin).await;
        }
    });

    let outputs = async {
        tokio::join!(
            pass_on(connection, STDOUT, stdout),
            pass_on(connection, STDERR, stderr),
        );
    };
    let stop = stop_asked(connection);
    tokio::pin!(outputs, stop);
    let (mut status, mut written, mut stopping) = (None, false, false);
    let finished = loop {
        if let Some(status) = &status
            && written
        {
            break match status {
                Ok(status) => Some(exit_code(*status)),
                Err(_) => None,
            };
        }
        tokio::select! {
            ended = child.child.wait(), if status.is_none() => status = Some(ended),
            () = &mut outputs, if !written => written = true,
            () = &mut stop, if !stopping => {
                stopping = true;
                child.kill();
            }
            _ = connection.closed() => break None,
        }
    };
    feeding.abort();

    match finished {
        Some(code) => {
            child.ended(code);
            if let Some(folder) = child.copy.take() {
                if send_changes(&mut send, &folder).await.is_err() {
                    return;
                }
                drop(folder);
            }
            if frame::send(&mut send, &RunMessage::Ended { code })
                .await
                .is_ok()
            {
                let _ = send.finish();
                let _ = timeout(HANG_UP_WAIT, connection.closed()).await;
            }
        }
        None => {
            child.stop().await;
        }
    }
}

async fn stop_asked(connection: &Connection) {
    loop {
        let Ok(mut stream) = connection.accept_uni().await else {
            return std::future::pending().await;
        };
        let mut tag = [0];
        if stream.read_exact(&mut tag).await.is_ok() && tag[0] == STOP {
            return;
        }
    }
}

async fn send_changes(send: &mut SendStream, copy: &Copy) -> Result<()> {
    let mut changes = copy.changes();
    loop {
        let item = changes.next_item().map_err(|path| {
            Error::Io(io::Error::other(format!(
                "could not read {}",
                path.display()
            )))
        })?;
        let Some(item) = item else {
            return Ok(());
        };
        frame::send(send, &RunMessage::Item(item)).await?;
    }
}

async fn pass_on<R>(connection: &Connection, tag: u8, from: Option<R>)
where
    R: AsyncRead + Unpin,
{
    let Ok(mut stream) = connection.open_uni().await else {
        return;
    };
    if stream.write_all(&[tag]).await.is_err() {
        return;
    }
    if let Some(mut from) = from {
        copy(&mut from, &mut stream).await;
    }
    let _ = stream.finish();
}

async fn copy<R, W>(from: &mut R, to: &mut W)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut chunk = vec![0; CHUNK];
    loop {
        let read = match from.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        if to.write_all(&chunk[..read]).await.is_err() {
            return;
        }
    }
}

pub(crate) async fn open(
    dialler: remote::Dialler<'_>,
    member: &EndpointAddr,
    network: NetworkId,
    command: Vec<Vec<u8>>,
    here: Option<Vec<u8>>,
    limit: Duration,
) -> Result<(Connection, SendStream, RecvStream), Failure> {
    let node = *member.id.as_bytes();
    let deadline = Instant::now() + limit;
    let unreachable = |reason: &str| Failure::Unreachable {
        node,
        reason: reason.to_owned(),
    };
    let not_accepted = || Failure::DoesNotAcceptRuns { node };

    dialler
        .members
        .connection(dialler.endpoint, member, limit)
        .await
        .map_err(|failure| match failure {
            Failure::Timeout { .. } => unreachable("the member did not answer"),
            Failure::Rejected { .. } => not_accepted(),
            failure => failure,
        })?;

    let dial_limit = deadline
        .saturating_duration_since(Instant::now())
        .min(RUN_DIAL_LIMIT);
    let Ok(Ok(connection)) = timeout(
        dial_limit,
        key_exchange::connect(dialler.endpoint, dialler.dialled, member.clone(), RUN_ALPN),
    )
    .await
    else {
        return Err(not_accepted());
    };

    let in_copy = here.is_some();
    let asked = timeout_at(deadline, async {
        let (mut send, mut recv) = connection.open_bi().await.ok()?;
        let network = *network.as_bytes();
        let start = match here {
            None => RunMessage::Start { network, command },
            Some(ignore) => RunMessage::StartHere {
                network,
                command,
                ignore,
            },
        };
        frame::send(&mut send, &start).await.ok()?;
        let answer = frame::recv(&mut recv).await.ok()??;
        Some((send, recv, answer))
    })
    .await;

    let failure = match asked {
        Ok(Some((send, recv, RunMessage::Started))) if !in_copy => {
            return Ok((connection, send, recv));
        }
        Ok(Some((send, recv, RunMessage::Ready))) if in_copy => {
            return Ok((connection, send, recv));
        }
        Ok(Some((_, _, RunMessage::NotAllowed))) => not_accepted(),
        Ok(Some((_, _, RunMessage::CouldNotStart))) => Failure::CouldNotStart { node },
        Ok(Some(_) | None) | Err(_) => {
            if refused(&connection).await {
                not_accepted()
            } else {
                unreachable("the member did not answer")
            }
        }
    };
    connection.close(CLOSE_DONE, b"done");

    Err(failure)
}

async fn refused(connection: &Connection) -> bool {
    match timeout(REASON_WAIT, connection.closed()).await {
        Ok(ConnectionError::ApplicationClosed(close)) => close.error_code == CLOSE_NOT_MEMBER,
        _ => false,
    }
}

pub(crate) async fn relay_copy(
    local: &mut ServerStream,
    connection: &Connection,
    send: &mut SendStream,
    recv: &mut RecvStream,
    node: [u8; 32],
) -> Result<[u8; 8], Option<Failure>> {
    let lost = || {
        connection.close(CLOSE_STOPPED, b"lost");
        Some(Failure::Unreachable {
            node,
            reason: "the connection was lost".to_owned(),
        })
    };
    loop {
        let Ok(Some(protocol::RunInput::Item(item))) = frame::recv(local).await else {
            connection.close(CLOSE_STOPPED, b"stopped");
            return Err(None);
        };
        let done = matches!(item, Item::Done);
        if frame::send(send, &RunMessage::Item(item)).await.is_err() {
            return Err(lost());
        }
        if done {
            break;
        }
    }

    tokio::select! {
        answer = frame::recv(recv) => match answer {
            Ok(Some(RunMessage::StartedHere { run })) => Ok(run),
            Ok(Some(RunMessage::CouldNotStart)) => {
                connection.close(CLOSE_DONE, b"done");
                Err(Some(Failure::CouldNotStart { node }))
            }
            _ => Err(lost()),
        },
        _ = frame::recv::<_, protocol::RunInput>(local) => {
            connection.close(CLOSE_STOPPED, b"stopped");
            Err(None)
        }
    }
}

pub(crate) async fn carry(
    local: &mut ServerStream,
    connection: Connection,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let (mut local_read, local_write) = tokio::io::split(local);
    let local_write = Mutex::new(local_write);

    let finished = async {
        let outputs = async {
            tokio::join!(
                relay_output(&connection, &local_write),
                relay_output(&connection, &local_write),
            )
        };
        let ended = async {
            loop {
                match frame::recv(&mut recv).await {
                    Ok(Some(RunMessage::Ended { code })) => return Some(code),
                    Ok(Some(RunMessage::Item(item))) => {
                        let item = protocol::RunOutput::Item(item);
                        if send_output(&local_write, item).await.is_err() {
                            return None;
                        }
                    }
                    _ => return None,
                }
            }
        };
        let (_, code) = tokio::join!(outputs, ended);
        code
    };

    let (queued, mut queue) = mpsc::unbounded_channel::<Option<Vec<u8>>>();
    let input = async {
        loop {
            match frame::recv(&mut local_read).await {
                Ok(Some(protocol::RunInput::Stdin(bytes))) => {
                    let _ = queued.send(Some(bytes));
                }
                Ok(Some(protocol::RunInput::StdinEnd)) => {
                    let _ = queued.send(None);
                }
                Ok(Some(protocol::RunInput::Stop)) => {
                    if let Ok(mut stream) = connection.open_uni().await {
                        let _ = stream.write_all(&[STOP]).await;
                        let _ = stream.finish();
                    }
                }
                Ok(Some(protocol::RunInput::Item(_))) => (),
                Ok(None) | Err(_) => return,
            }
        }
    };

    let feeding = async {
        let granted = send_output(&local_write, protocol::RunOutput::StdinCredit(STDIN_CREDIT));
        if granted.await.is_ok() {
            while let Some(item) = queue.recv().await {
                let Some(bytes) = item else {
                    let _ = send.finish();
                    break;
                };
                if send.write_all(&bytes).await.is_err() {
                    break;
                }
                let credit = protocol::RunOutput::StdinCredit(
                    u32::try_from(bytes.len()).expect("a chunk of stdin is small"),
                );
                if send_output(&local_write, credit).await.is_err() {
                    break;
                }
            }
        }
        std::future::pending::<()>().await;
    };

    let ended = tokio::select! {
        code = finished => Some(code),
        () = input => None,
        () = feeding => None,
    };

    match ended {
        Some(Some(code)) => {
            let _ = send_output(&local_write, protocol::RunOutput::Exited(code)).await;
            connection.close(CLOSE_DONE, b"done");
        }
        Some(None) => {
            let _ = send_output(&local_write, protocol::RunOutput::Lost).await;
            connection.close(CLOSE_STOPPED, b"lost");
        }
        None => connection.close(CLOSE_STOPPED, b"stopped"),
    }
}

async fn relay_output<W>(connection: &Connection, local: &Mutex<W>)
where
    W: AsyncWrite + Unpin,
{
    let Ok(mut stream) = connection.accept_uni().await else {
        return;
    };
    let mut tag = [0];
    if stream.read_exact(&mut tag).await.is_err() {
        return;
    }

    let mut chunk = vec![0; CHUNK];
    loop {
        let read = match AsyncReadExt::read(&mut stream, &mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        let bytes = chunk[..read].to_vec();
        let output = match tag[0] {
            STDERR => protocol::RunOutput::Stderr(bytes),
            _ => protocol::RunOutput::Stdout(bytes),
        };
        if send_output(local, output).await.is_err() {
            return;
        }
    }
}

async fn send_output<W>(local: &Mutex<W>, output: protocol::RunOutput) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut local = local.lock().await;
    frame::send(&mut *local, &output).await
}

pub(crate) fn halves(stream: ClientStream, here: Option<Here>) -> (RunInput, RunOutput) {
    let (reader, writer) = tokio::io::split(stream);
    let credit = Arc::new(Semaphore::new(0));
    (
        RunInput {
            writer: Arc::new(Mutex::new(writer)),
            credit: Arc::clone(&credit),
        },
        RunOutput {
            reader,
            credit,
            here,
            pending: VecDeque::new(),
        },
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEvent {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    Exited(i32),
    Lost,
    Kept { path: PathBuf, beside: PathBuf },
}

#[derive(Debug)]
pub struct RunInput {
    writer: Arc<Mutex<WriteHalf<ClientStream>>>,
    credit: Arc<Semaphore>,
}

#[derive(Debug, Clone)]
pub struct RunStop {
    writer: Arc<Mutex<WriteHalf<ClientStream>>>,
}

#[derive(Debug)]
pub struct RunOutput {
    reader: ReadHalf<ClientStream>,
    credit: Arc<Semaphore>,
    here: Option<Here>,
    pending: VecDeque<Result<RunEvent>>,
}

pub(crate) struct Here {
    root: PathBuf,
    ignore: Ignore,
    original: Manifest,
    run: String,
    runs: PathBuf,
    changes: Option<folder::Changes>,
}

impl std::fmt::Debug for Here {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Here")
            .field("root", &self.root)
            .field("run", &self.run)
            .finish_non_exhaustive()
    }
}

impl Here {
    pub(crate) fn new(
        root: PathBuf,
        ignore: &[u8],
        original: Manifest,
        run: RunId,
        runs: PathBuf,
    ) -> Self {
        Self {
            root,
            ignore: Ignore::new(ignore),
            original,
            run: run.to_string(),
            runs,
            changes: None,
        }
    }

    fn receive(&mut self, item: Item) -> Result<()> {
        let changes = if let Some(changes) = &mut self.changes {
            changes
        } else {
            let dir = self.runs.join(format!("{}-back", self.run));
            self.changes.insert(folder::Changes::new(dir)?)
        };
        changes.receive(item).map_err(Error::Io)
    }

    fn finish(&mut self, code: i32) -> VecDeque<Result<RunEvent>> {
        let Some(changes) = self.changes.take().filter(folder::Changes::done) else {
            return VecDeque::from([Ok(RunEvent::Lost)]);
        };
        let applied = folder::apply(
            &self.root,
            &self.ignore,
            &self.original,
            &changes,
            &self.run,
        );
        let mut events: VecDeque<_> = applied
            .kept
            .into_iter()
            .map(|(path, beside)| Ok(RunEvent::Kept { path, beside }))
            .collect();
        events.push_back(match applied.failed {
            Some(path) => Err(Error::CouldNotBringBack { path }),
            None => Ok(RunEvent::Exited(code)),
        });
        events
    }
}

impl RunInput {
    pub async fn stdin(&mut self, bytes: &[u8]) -> Result<()> {
        for chunk in bytes.chunks(CHUNK) {
            let credit = self
                .credit
                .acquire_many(u32::try_from(chunk.len()).expect("a chunk is small"))
                .await
                .map_err(|_| Error::Io(io::Error::other("the run is over")))?;
            credit.forget();
            let mut writer = self.writer.lock().await;
            frame::send(&mut *writer, &protocol::RunInput::Stdin(chunk.to_vec())).await?;
        }
        Ok(())
    }

    pub async fn end_stdin(&mut self) -> Result<()> {
        let mut writer = self.writer.lock().await;
        frame::send(&mut *writer, &protocol::RunInput::StdinEnd).await
    }

    #[must_use]
    pub fn stopper(&self) -> RunStop {
        RunStop {
            writer: Arc::clone(&self.writer),
        }
    }
}

impl RunStop {
    pub async fn stop(&self) -> Result<()> {
        let mut writer = self.writer.lock().await;
        frame::send(&mut *writer, &protocol::RunInput::Stop).await
    }
}

impl RunOutput {
    pub async fn next(&mut self) -> Result<RunEvent> {
        if let Some(event) = self.pending.pop_front() {
            return event;
        }
        loop {
            let output = match frame::recv(&mut self.reader).await {
                Ok(Some(output)) => output,
                Ok(None) => return Ok(self.lost()),
                Err(Error::Io(err)) if err.kind() != io::ErrorKind::InvalidData => {
                    return Ok(self.lost());
                }
                Err(err) => return Err(err),
            };

            return Ok(match output {
                protocol::RunOutput::Stdout(bytes) => RunEvent::Stdout(bytes),
                protocol::RunOutput::Stderr(bytes) => RunEvent::Stderr(bytes),
                protocol::RunOutput::Exited(code) => match &mut self.here {
                    Some(here) => {
                        self.pending = here.finish(code);
                        return self.pending.pop_front().unwrap_or(Ok(RunEvent::Lost));
                    }
                    None => RunEvent::Exited(code),
                },
                protocol::RunOutput::Lost => self.lost(),
                protocol::RunOutput::StdinCredit(bytes) => {
                    self.credit.add_permits(bytes as usize);
                    continue;
                }
                protocol::RunOutput::Item(item) => {
                    if let Some(here) = &mut self.here {
                        here.receive(item)?;
                    }
                    continue;
                }
            });
        }
    }

    fn lost(&mut self) -> RunEvent {
        if let Some(here) = &mut self.here {
            here.changes = None;
        }
        RunEvent::Lost
    }
}
