//! How a member runs a command on another node, and how the command's input, output and exit code
//! travel.
//!
//! # The problem
//!
//! A person on a laptop wants to run `nvidia-smi` on forge, as if it ran in their terminal: its
//! output on their screen as it comes, what they type sent to it, and its exit code theirs. The
//! laptop can't start a process on forge, so the forge node does, for a member it allows:
//!
//! ```text
//! noos run  <->  laptop node  <== iroh: noos/run/1 ==>  forge node  <->  the command's pipes
//!       local socket
//! ```
//!
//! `noos run` asks its own node, on the node's local socket, to run the command on the member;
//! that node dials the member on `noos/run/1`, and the member starts the command, with no shell,
//! as the user its node runs as, in that user's home directory, with its node's environment.
//!
//! # The protocol
//!
//! `noos/run/1`, apart from the other protocols, so a node on noos 0.1.15 or earlier, which
//! doesn't speak it, refuses the dial and nothing else changes for it. One connection per run:
//!
//! ```text
//! dialler                                   answerer
//! opens a stream: Start { network, command } ->  a member it allows: starts the command
//!                                           <-  Started
//! the command's stdin, then the stream's end ->  the command's stdin, then its end
//!                                           <-  a stream it opens: 1, then the command's stdout
//!                                           <-  a stream it opens: 2, then the command's stderr
//!                                           <-  Ended { code }, once both streams are done
//! closes the connection
//! ```
//!
//! The answerer answers `NotAllowed` to a member it doesn't let run commands, and `CouldNotStart`
//! when the command didn't start, and then nothing more. A dialler that isn't a member of the
//! answerer's network is closed on with a reason before anything is read, and one that claims
//! another network as soon as it says so.
//!
//! # Stopping
//!
//! A connection that closes before the command ends, whichever end closed it or lost it, stops
//! the command: on Linux and macOS the command runs in a process group of its own, and the whole
//! group is killed; on Windows the command is. That is how `noos run` stops it on Ctrl+C: it hangs
//! up on its node, which closes the connection. And it is what happens when the member's node
//! stops.
//!
//! # Carrying stdin
//!
//! A command on the member that doesn't read its stdin stops taking it once the pipes and the
//! connection's window are full. The node that asked for the run must still read every frame
//! `noos run` sends it, since a `noos run` that hangs up, on Ctrl+C say, is what stops the
//! command, and a node that stopped reading wouldn't hear it. So `noos run` sends stdin only
//! against credit: the node grants [`STDIN_CREDIT`] bytes as the run starts, and grants each
//! byte again once it has passed it on to the member. What a node holds for a run is bounded by
//! that, and it reads `noos run`'s frames whatever the member does with them.
//!
//! # Telling a member that doesn't speak it from one that isn't there
//!
//! As for a forward (see [`forward`](crate::forward)): a node first reaches the member on the
//! member protocol, so one that can't be reached that way is unreachable, one that closes it
//! because it doesn't list this node refuses, and one that answers it and then refuses
//! `noos/run/1` doesn't accept runs.
//!
//! A member on 0.1.15 agrees its keys with X25519MLKEM768, and refuses the protocol without
//! saying so (see [`key_exchange`](crate::key_exchange#a-protocol-the-other-node-doesnt-speak)):
//! the dial just gets no answer. A member that has just answered on the member protocol answers a
//! dial within moments, so one whose dial on `noos/run/1` gets no answer within
//! [`RUN_DIAL_LIMIT`] is taken not to accept runs either.

use std::{ffi::OsString, io, process::Stdio, sync::Arc, time::Duration};

use iroh::{
    Endpoint, EndpointAddr,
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
    frame,
    key_exchange::{self, Dialled},
    local::{ClientStream, ServerStream},
    network_store::NetworkStore,
    protocol::{self, Failure},
    remote,
    runs_log::{RunId, RunsLog},
};

/// The ALPN a member runs a command on another node on.
pub(crate) const RUN_ALPN: &[u8] = b"noos/run/1";

/// How long a dialler waits for a member that just answered on the member protocol to take a dial
/// on `noos/run/1`, before it takes the member not to speak it: see
/// [the module](self#telling-a-member-that-doesnt-speak-it-from-one-that-isnt-there).
const RUN_DIAL_LIMIT: Duration = Duration::from_secs(5);

/// How long an answerer waits for the dialler's `Start`.
const START_LIMIT: Duration = Duration::from_secs(10);

/// How long an answerer that has said all it has to say waits for the dialler to hang up.
const HANG_UP_WAIT: Duration = Duration::from_secs(10);

/// How long a dialler waits to read why a connection it was refused on was closed.
const REASON_WAIT: Duration = Duration::from_secs(1);

/// Why a node closed a run connection: the dialler is not a member of its network.
const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

/// The reason sent with [`CLOSE_NOT_MEMBER`].
const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

/// Why a dialler hung up on a run: the run is over.
const CLOSE_DONE: VarInt = VarInt::from_u32(0);

/// Why a dialler hung up on a run before it was over: whoever asked for it is gone, so the
/// command is stopped.
const CLOSE_STOPPED: VarInt = VarInt::from_u32(2);

/// The first byte of the stream that carries a command's stdout.
const STDOUT: u8 = 1;

/// The first byte of the stream that carries a command's stderr.
const STDERR: u8 = 2;

/// How much of a stream is read at once: well within a frame, so a chunk fits one.
const CHUNK: usize = 32 * 1024;

/// How many bytes of stdin a command may send its node ahead of what the node has passed on to the
/// member: see [carrying stdin](self#carrying-stdin).
const STDIN_CREDIT: u32 = 256 * 1024;

/// A message on `noos/run/1`'s first stream.
#[derive(Debug, Serialize, Deserialize)]
enum RunMessage {
    /// What the dialler sends first: the network it claims to be a member of, and the program and
    /// its arguments.
    Start {
        network: [u8; NetworkId::LEN],
        command: Vec<Vec<u8>>,
    },
    /// "It runs": from here on, the dialler's half of the stream is the command's stdin.
    Started,
    /// "You may not run commands on me."
    NotAllowed,
    /// "You may, and it didn't start."
    CouldNotStart,
    /// "It ended, with this exit code", once every byte it wrote is sent.
    Ended { code: i32 },
}

/// `noos/run/1`, as the answerer: members of this node's network only, and only those it allows.
#[derive(Debug, Clone)]
pub(crate) struct RunHandler {
    network: Arc<NetworkStore>,
    accept: Arc<AcceptRuns>,
    log: Arc<RunsLog>,
}

impl RunHandler {
    pub(crate) fn new(
        network: Arc<NetworkStore>,
        accept: Arc<AcceptRuns>,
        log: Arc<RunsLog>,
    ) -> Self {
        Self {
            network,
            accept,
            log,
        }
    }
}

impl ProtocolHandler for RunHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = NodeId::from(connection.remote_id());

        // Membership first, before anything is read: a stranger learns nothing, and leaves no line
        // in the log.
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
        let Ok(Some((send, recv, RunMessage::Start { network, command }))) = started else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        };
        let same_network = self.network.network_id() == Some(NetworkId::from_bytes(network));
        if !same_network || self.network.membership(remote).is_none() {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        }

        if !self.accept.allows(remote) {
            // Refused whether or not the refusal could be written down.
            let _ = self.log.refused(remote, &command);
            answer(&connection, send, RunMessage::NotAllowed).await;
            return Ok(());
        }

        // A command starts only with its log open to say so: one that can't be written isn't run.
        let Ok(start_line) = self.log.open_for_start() else {
            answer(&connection, send, RunMessage::CouldNotStart).await;
            return Ok(());
        };
        let Some(child) = start(&command) else {
            answer(&connection, send, RunMessage::CouldNotStart).await;
            return Ok(());
        };
        let mut child = Running::new(child);
        let run = RunId::generate();
        if start_line.started(remote, run, &command).is_err() {
            child.stop().await;
            answer(&connection, send, RunMessage::CouldNotStart).await;
            return Ok(());
        }
        // From here its end is written down however this run ends, a node that stops included.
        child.record(Arc::clone(&self.log), remote, run);

        serve(&connection, &mut child, send, recv).await;
        Ok(())
    }
}

/// Answer `message` on `send` and end it, then hold the connection until the dialler hangs up,
/// which it does once it has the answer: closing first is how an answer that was sent turns into
/// one that never arrived.
async fn answer(connection: &Connection, mut send: SendStream, message: RunMessage) {
    let _ = frame::send(&mut send, &message).await;
    let _ = send.finish();
    let _ = timeout(HANG_UP_WAIT, connection.closed()).await;
}

/// Start `command`: the program, then its arguments, with no shell, with piped stdin, stdout and
/// stderr, in the home directory of the user this node runs as, with this node's environment.
/// `None` when it didn't start.
fn start(command: &[Vec<u8>]) -> Option<Child> {
    let (program, args) = command.split_first()?;

    let mut started = Command::new(os_string(program));
    started
        .args(args.iter().map(|arg| os_string(arg)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(home) = std::env::home_dir() {
        started.current_dir(home);
    }
    // A group of its own, so stopping it stops what it started too.
    #[cfg(unix)]
    started.process_group(0);
    // A node in the background has no console, and a console program it starts would otherwise
    // get a window of its own.
    #[cfg(windows)]
    started.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);

    started.spawn().ok()
}

/// An argument as the system takes it: its bytes as they are on Unix, and as UTF-8, with what
/// isn't replaced, on Windows.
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

/// A command that is running, stopped if this is dropped before it ends: a node that stops stops
/// the commands it runs. Once its start is in `runs.log`, its end is written there too, once,
/// however it ends: by itself, stopped, or dropped with the task that ran it.
struct Running {
    child: Child,
    /// Where its end is written, once its start is.
    record: Option<Record>,
}

/// Where a run's end goes: the log, the member that asked, and the run.
struct Record {
    log: Arc<RunsLog>,
    node: NodeId,
    run: RunId,
}

/// The exit code of a command stopped with [`Running::kill`]: 128 + SIGKILL's 9 on Linux and
/// macOS, and the 1 that ending a process gives it on Windows.
const KILLED: i32 = if cfg!(windows) { 1 } else { 137 };

impl Running {
    fn new(child: Child) -> Self {
        Self {
            child,
            record: None,
        }
    }

    /// Write its end in `log`, as `node`'s run `run`, when it ends.
    fn record(&mut self, log: Arc<RunsLog>, node: NodeId, run: RunId) {
        self.record = Some(Record { log, node, run });
    }

    /// It ended with `code`: write that down, if its start was, and only the first time.
    fn ended(&mut self, code: i32) {
        if let Some(Record { log, node, run }) = self.record.take() {
            let _ = log.ended(node, run, code);
        }
    }

    /// Stop it, and what it started on Unix, wait for it to end, and write down its end: its exit
    /// code.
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
            .and_then(|pid| rustix::process::Pid::from_raw(pid as i32))
        {
            // The process group this command leads, which it was started in.
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        let _ = self.child.start_kill();
    }
}

impl Drop for Running {
    /// Dropped before it ended, as a node that stops drops the runs it serves: stop it, and write
    /// its end down with the code that stopping it gives, since it can't be waited for here.
    fn drop(&mut self) {
        let code = match self.child.try_wait() {
            Ok(Some(status)) => exit_code(status),
            Ok(None) | Err(_) => {
                self.kill();
                KILLED
            }
        };
        self.ended(code);
    }
}

/// The exit code `noos run` exits with for `status`: the command's own, or on Linux and macOS
/// 128 + `N` for a command ended by signal `N`.
fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    status.code().unwrap_or(-1)
}

/// Say the command runs, and carry its stdin, stdout and stderr until it ends, then write down its
/// end and say how it ended; or stop it, if the connection closes first.
async fn serve(
    connection: &Connection,
    child: &mut Running,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    if frame::send(&mut send, &RunMessage::Started).await.is_err() {
        child.stop().await;
        return;
    }

    let stdin = child.child.stdin.take();
    let stdout = child.child.stdout.take();
    let stderr = child.child.stderr.take();

    // Fed for as long as the dialler sends anything and the command takes it; its end, or the
    // command's, is the end of the command's stdin.
    let feeding = tokio::spawn(async move {
        if let Some(mut stdin) = stdin {
            copy(&mut recv, &mut stdin).await;
        }
    });

    let finished = async {
        let (_, _, status) = tokio::join!(
            pass_on(connection, STDOUT, stdout),
            pass_on(connection, STDERR, stderr),
            child.child.wait(),
        );
        status
    };
    let finished = tokio::select! {
        status = finished => status.ok().map(exit_code),
        _ = connection.closed() => None,
    };
    feeding.abort();

    match finished {
        Some(code) => {
            // Written down before the dialler hears of it, so a `noos run` that has exited has its
            // run's end in the log.
            child.ended(code);
            if frame::send(&mut send, &RunMessage::Ended { code })
                .await
                .is_ok()
            {
                let _ = send.finish();
                // The dialler hangs up once it has read everything.
                let _ = timeout(HANG_UP_WAIT, connection.closed()).await;
            }
        }
        None => {
            child.stop().await;
        }
    }
}

/// Open a stream that starts with `tag` and carries what `from` gives until it ends.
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

/// Copy `from` to `to` until `from` ends or either fails.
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

/// A connection on which `member` runs `command`, ready for its stdin and output: the iroh
/// connection, and its first stream. See [the module](self).
///
/// `member` is the address this node's record holds for it. Everything up to the answer is
/// bounded by `limit`.
pub(crate) async fn open(
    endpoint: &Endpoint,
    dialled: &Dialled,
    members: &remote::MemberHandler,
    member: &EndpointAddr,
    network: NetworkId,
    command: Vec<Vec<u8>>,
    limit: Duration,
) -> Result<(Connection, SendStream, RecvStream), Failure> {
    let node = *member.id.as_bytes();
    let deadline = Instant::now() + limit;
    let unreachable = |reason: &str| Failure::Unreachable {
        node,
        reason: reason.to_owned(),
    };
    let not_accepted = || Failure::DoesNotAcceptRuns { node };

    // Whether the member is there and counts this node as a member, which the member protocol
    // says.
    members
        .connection(endpoint, member, limit)
        .await
        .map_err(|failure| match failure {
            Failure::Timeout { .. } => unreachable("the member did not answer"),
            Failure::Rejected { .. } => not_accepted(),
            failure => failure,
        })?;

    // It is there, so a dial it refuses, or doesn't answer, is a protocol it doesn't speak.
    let dial_limit = deadline
        .saturating_duration_since(Instant::now())
        .min(RUN_DIAL_LIMIT);
    let connection = match timeout(
        dial_limit,
        key_exchange::connect(endpoint, dialled, member.clone(), RUN_ALPN),
    )
    .await
    {
        Ok(Ok(connection)) => connection,
        Ok(Err(_)) | Err(_) => return Err(not_accepted()),
    };

    let asked = timeout_at(deadline, async {
        let (mut send, mut recv) = connection.open_bi().await.ok()?;
        let start = RunMessage::Start {
            network: *network.as_bytes(),
            command,
        };
        frame::send(&mut send, &start).await.ok()?;
        let answer = frame::recv(&mut recv).await.ok()??;
        Some((send, recv, answer))
    })
    .await;

    let failure = match asked {
        Ok(Some((send, recv, RunMessage::Started))) => return Ok((connection, send, recv)),
        Ok(Some((_, _, RunMessage::NotAllowed))) => not_accepted(),
        Ok(Some((_, _, RunMessage::CouldNotStart))) => Failure::CouldNotStart { node },
        Ok(Some(_)) | Ok(None) | Err(_) => match refused(&connection).await {
            true => not_accepted(),
            false => unreachable("the member did not answer"),
        },
    };
    connection.close(CLOSE_DONE, b"done");

    Err(failure)
}

/// Whether the answerer closed `connection` on this node as not a member.
async fn refused(connection: &Connection) -> bool {
    match timeout(REASON_WAIT, connection.closed()).await {
        Ok(ConnectionError::ApplicationClosed(close)) => close.error_code == CLOSE_NOT_MEMBER,
        _ => false,
    }
}

/// Carry a run between the command on `local`, which asked for it, and the member on
/// `connection`, until the run ends, either end closes, or the connection is lost; then close the
/// connection, which stops the command unless it ended.
pub(crate) async fn carry(
    local: &mut ServerStream,
    connection: Connection,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let (mut local_read, local_write) = tokio::io::split(local);
    let local_write = Mutex::new(local_write);

    // Everything the member sends, until it says the command ended: its stdout and stderr, each
    // on a stream of its own, and `Ended` on the first.
    let finished = async {
        let outputs = async {
            tokio::join!(
                relay_output(&connection, &local_write),
                relay_output(&connection, &local_write),
            )
        };
        let ended = async {
            match frame::recv(&mut recv).await {
                Ok(Some(RunMessage::Ended { code })) => Some(code),
                _ => None,
            }
        };
        let (_, code) = tokio::join!(outputs, ended);
        code
    };

    // What the command sends, read whatever the member does with it: the stdin of the command on
    // the member, and its end, queued for `feeding`. Ends when the command hangs up. The queue
    // holds at most the credit the command was given: see [carrying stdin](self#carrying-stdin).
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
                Ok(None) | Err(_) => return,
            }
        }
    };

    // The queued stdin, passed on to the member, granting the command each byte again once it has
    // been; then its end. Never ends of itself.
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
                let credit = protocol::RunOutput::StdinCredit(bytes.len() as u32);
                if send_output(&local_write, credit).await.is_err() {
                    break;
                }
            }
        }
        std::future::pending::<()>().await
    };

    let ended = tokio::select! {
        code = finished => Some(code),
        () = input => None,
        () = feeding => None,
    };

    match ended {
        // The run is over, and every byte of it was passed on.
        Some(Some(code)) => {
            let _ = send_output(&local_write, protocol::RunOutput::Exited(code)).await;
            connection.close(CLOSE_DONE, b"done");
        }
        // The member stopped answering before the command ended.
        Some(None) => {
            let _ = send_output(&local_write, protocol::RunOutput::Lost).await;
            connection.close(CLOSE_STOPPED, b"lost");
        }
        // Whoever asked is gone.
        None => connection.close(CLOSE_STOPPED, b"stopped"),
    }
}

/// Take the next output stream the member opens, and pass what it carries on to the command as
/// stdout or stderr, as its first byte says.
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

/// Send `output` to the command, one frame at a time.
async fn send_output<W>(local: &Mutex<W>, output: protocol::RunOutput) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut local = local.lock().await;
    frame::send(&mut *local, &output).await
}

/// The two halves of a connection to the local node that carries a run, once the node answered
/// [`Reply::Running`](crate::protocol::Reply::Running): what [`Client::run`](crate::Client::run) returns.
pub(crate) fn halves(stream: ClientStream) -> (RunInput, RunOutput) {
    let (reader, writer) = tokio::io::split(stream);
    let credit = Arc::new(Semaphore::new(0));
    (
        RunInput {
            writer,
            credit: Arc::clone(&credit),
        },
        RunOutput { reader, credit },
    )
}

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
    /// A local node that stops is one way to lose it.
    Lost,
}

/// The half of a run that sends the command its standard input. Dropping it, with its
/// [`RunOutput`], stops the command.
#[derive(Debug)]
pub struct RunInput {
    writer: WriteHalf<ClientStream>,
    /// The bytes of stdin the node will take now: see [carrying stdin](self#carrying-stdin).
    credit: Arc<Semaphore>,
}

/// The half of a run that reports what the command does.
#[derive(Debug)]
pub struct RunOutput {
    reader: ReadHalf<ClientStream>,
    /// What the node grants is added here, for [`RunInput`] to send against.
    credit: Arc<Semaphore>,
}

impl RunInput {
    /// Send `bytes` to the command's standard input, waiting while the node holds as much of it as
    /// it takes ahead of the member: a command that isn't reading its stdin makes this wait. The
    /// node's grants arrive through [`RunOutput::next`], so something must be reading that.
    pub async fn stdin(&mut self, bytes: &[u8]) -> Result<()> {
        for chunk in bytes.chunks(CHUNK) {
            let credit = self
                .credit
                .acquire_many(chunk.len() as u32)
                .await
                .map_err(|_| Error::Io(io::Error::other("the run is over")))?;
            credit.forget();
            frame::send(&mut self.writer, &protocol::RunInput::Stdin(chunk.to_vec())).await?;
        }
        Ok(())
    }

    /// Close the command's standard input.
    pub async fn end_stdin(&mut self) -> Result<()> {
        frame::send(&mut self.writer, &protocol::RunInput::StdinEnd).await
    }
}

impl RunOutput {
    /// What the command did next. After [`RunEvent::Exited`] or [`RunEvent::Lost`], nothing more
    /// comes.
    pub async fn next(&mut self) -> Result<RunEvent> {
        loop {
            let output = match frame::recv(&mut self.reader).await {
                Ok(Some(output)) => output,
                // The node hung up, or stopped, before the command ended.
                Ok(None) => return Ok(RunEvent::Lost),
                Err(Error::Io(err)) if err.kind() != io::ErrorKind::InvalidData => {
                    return Ok(RunEvent::Lost);
                }
                Err(err) => return Err(err),
            };

            return Ok(match output {
                protocol::RunOutput::Stdout(bytes) => RunEvent::Stdout(bytes),
                protocol::RunOutput::Stderr(bytes) => RunEvent::Stderr(bytes),
                protocol::RunOutput::Exited(code) => RunEvent::Exited(code),
                protocol::RunOutput::Lost => RunEvent::Lost,
                // More stdin the node takes, for [`RunInput::stdin`], and nothing to report.
                protocol::RunOutput::StdinCredit(bytes) => {
                    self.credit.add_permits(bytes as usize);
                    continue;
                }
            });
        }
    }
}
