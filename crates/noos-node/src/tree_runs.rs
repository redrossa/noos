//! Commands run through a node's file tree: the root's `run/`, where the node chooses where the
//! command runs as `noos run` without a node ID does, and each member's `nodes/<NODE_ID>/run/`,
//! which runs it on that member as `noos run <NODE_ID>` does.
//!
//! # The problem
//!
//! An agent that only reads and writes files wants to run `nvidia-smi` wherever there is a GPU,
//! see what it prints, and how it ended. It has no terminal to give `noos run`, so a run is files:
//!
//! ```text
//! exec 3<> run/new                       open `new` to read and write
//! echo '{"command":["nvidia-smi"]}' >&3  one JSON line starts the run
//! read n <&3                             the same open then reads its number: 1
//! cat run/1/stdout                       everything it wrote, waiting at the end until it ends
//! cat run/1/status                       waits until it ends, then its exit code
//! ```
//!
//! # A run's files
//!
//! - `node`: the ID of the node it runs on.
//! - `stdin`: writes go to the command's stdin, and once the last handle opened to write to it is
//!   closed, the command's stdin is closed. A write after that, or after the command ended, fails
//!   with `EPIPE`.
//! - `stdout` and `stderr`: everything the command wrote there, kept in memory from its start. A
//!   read at the end waits until more arrives or the command ends.
//! - `status`: a read waits until the command ends, then gives the code `noos run` would exit
//!   with: the command's own, 128 + `N` for one ended by signal `N`, and 255 when the run is lost,
//!   as when the member's node stops.
//!
//! # How a run starts
//!
//! The line is a JSON object: `command`, an array of one or more strings, and in the root's
//! `run/new` also `cpus`, a whole number from 1, and `memory` and `gpu_memory`, sizes as `noos
//! run` takes them, such as `"16GiB"`. Anything else, another key or one of those three in a
//! member's `run/new` included, is `EINVAL`, and so is a second line written to the same open.
//!
//! The root's run goes where [`places`] says, from what this node holds as `noos resources` does:
//! this node when it fits, which starts the command itself, and otherwise the members that fit in
//! turn, passing over one that can't be reached or doesn't accept it while there is another. A
//! member's run goes to that member. A member's run is asked of this node on its own socket, as
//! `noos run <NODE_ID>` asks it, so it travels on `noos/run/1` and is in the member's `runs.log`.
//! Either way the command runs in the home folder of the user the node that runs it runs as, with
//! that node's environment: a 9P client has no current folder to copy.
//!
//! A run that can't start fails the write: `ENOSPC` when no node has room, `EHOSTUNREACH` when the
//! member can't be reached, `EACCES` when it doesn't accept `noos run` from this node, and `EIO`
//! otherwise, a command that can't be started included.
//!
//! A run started through the root's `run/` is only there, not in its member's `run/`. Runs are
//! numbered from 1 in each `run/`, from when the node started.
//!
//! # When a run goes
//!
//! Closing every handle to a run's files doesn't stop its command. Once the command has ended
//! and none of the run's files is open, its directory stays for [`Config::run_keep`], 60 seconds,
//! and then goes, with everything it kept. A node that stops stops the commands it runs, and its
//! members stop theirs once it hangs up.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::ChildStdin,
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
};

use crate::{
    Client, Config, Error, Needs, NodeId, Place, Resources, RunEvent, RunInput, RunOutput,
    ninep::{Access, EACCES, EHOSTUNREACH, EINVAL, EIO, ENOSPC, EPIPE},
    parse_size, places,
    run::Running,
    tries_next,
};

/// The code `noos run` exits with for a failure of its own: what `status` gives for a run that
/// was lost.
const RUN_FAILURE: i32 = 255;

/// How much of a command's output is read at once.
const CHUNK: usize = 32 * 1024;

/// Which `run/` a run was started through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Scope {
    /// The root's, where noos chooses the node.
    Anywhere,
    /// A member's, which runs on that member.
    Member(NodeId),
}

/// A file in a run's directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunFile {
    Node,
    Status,
    Stderr,
    Stdin,
    Stdout,
}

impl RunFile {
    /// Every file in a run's directory, in the order it lists them: by name.
    pub(crate) const ALL: [RunFile; 5] = [
        RunFile::Node,
        RunFile::Status,
        RunFile::Stderr,
        RunFile::Stdin,
        RunFile::Stdout,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            RunFile::Node => "node",
            RunFile::Status => "status",
            RunFile::Stderr => "stderr",
            RunFile::Stdin => "stdin",
            RunFile::Stdout => "stdout",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<RunFile> {
        RunFile::ALL.into_iter().find(|file| file.name() == name)
    }

    /// Its permission bits: `stdin` takes writes and can't be read, and the rest are read-only.
    pub(crate) fn mode(self) -> u32 {
        match self {
            RunFile::Stdin => 0o222,
            _ => 0o444,
        }
    }
}

/// What a line written to a `run/new` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request {
    /// The program and its arguments.
    pub(crate) command: Vec<String>,
    /// What it needs of the node it runs on, from the root's `run/new` only.
    pub(crate) needs: Needs,
}

/// The request in `bytes`, written to the `run/new` of `scope`: one line, with or without its
/// newline, holding a JSON object. Anything else is `EINVAL`: see [the module](self).
pub(crate) fn parse_request(bytes: &[u8], scope: Scope) -> Result<Request, u32> {
    let text = std::str::from_utf8(bytes).map_err(|_| EINVAL)?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.contains('\n') {
        return Err(EINVAL);
    }
    let value: serde_json::Value = serde_json::from_str(line).map_err(|_| EINVAL)?;
    let object = value.as_object().ok_or(EINVAL)?;

    let mut command = None;
    let mut needs = Needs::default();
    for (key, value) in object {
        match (key.as_str(), scope) {
            ("command", _) => {
                let args = value.as_array().ok_or(EINVAL)?;
                let args = args
                    .iter()
                    .map(|arg| arg.as_str().map(str::to_owned).ok_or(EINVAL))
                    .collect::<Result<Vec<_>, _>>()?;
                if args.is_empty() {
                    return Err(EINVAL);
                }
                command = Some(args);
            }
            ("cpus", Scope::Anywhere) => {
                let cpus = value.as_u64().filter(|cpus| *cpus >= 1).ok_or(EINVAL)?;
                needs.cpus = Some(cpus);
            }
            ("memory", Scope::Anywhere) => needs.memory = Some(size(value)?),
            ("gpu_memory", Scope::Anywhere) => needs.gpu_memory = Some(size(value)?),
            _ => return Err(EINVAL),
        }
    }

    Ok(Request {
        command: command.ok_or(EINVAL)?,
        needs,
    })
}

/// A size, as `noos run --memory` takes it, in bytes.
fn size(value: &serde_json::Value) -> Result<u64, u32> {
    let text = value.as_str().ok_or(EINVAL)?;
    parse_size(text).map_err(|_| EINVAL)
}

/// The errno a run that `err` stopped from starting fails the write with.
fn start_errno(err: &Error) -> u32 {
    match err {
        Error::Unreachable { .. } | Error::Timeout { .. } => EHOSTUNREACH,
        Error::Rejected { .. } | Error::DoesNotAcceptRuns { .. } => EACCES,
        _ => EIO,
    }
}

/// The runs started through a node's file tree, by the `run/` they were started through.
pub(crate) struct TreeRuns {
    inner: Arc<Inner>,
}

struct Inner {
    /// The node's own config: what a member's run is asked of the node on.
    config: Config,
    /// This node.
    this: NodeId,
    /// How long a run's directory stays once its command ended and nothing in it is open.
    keep: Duration,
    dirs: Mutex<HashMap<Scope, Dir>>,
}

/// One `run/`: the number of the last run it started, and its runs still there.
#[derive(Default)]
struct Dir {
    last: u64,
    runs: BTreeMap<u64, Arc<Run>>,
}

/// One run.
pub(crate) struct Run {
    /// The node it runs on.
    node: NodeId,
    state: Mutex<State>,
    /// Bumped whenever `state` changes, for the reads that wait.
    changed: watch::Sender<u64>,
    /// What is written to `stdin`, to the task that carries the run.
    stdin: mpsc::UnboundedSender<Stdin>,
    /// The task that carries the run, stopped when the node stops.
    driver: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Default)]
struct State {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// The code `status` gives, once the command ended.
    code: Option<i32>,
    /// How many handles to the run's files are open.
    open: usize,
    /// How many of them are `stdin`, opened to write.
    writers: usize,
    /// Whether the command's stdin was closed.
    stdin_closed: bool,
    /// Since when the command has ended with nothing open: the directory goes `keep` after.
    idle_since: Option<Instant>,
}

/// What `stdin` passes on to the command.
enum Stdin {
    /// Bytes, and what to say once they are passed on, or not.
    Bytes(Vec<u8>, oneshot::Sender<bool>),
    /// The end of the command's stdin.
    End,
}

/// How a run that started is carried.
enum Started {
    /// This node runs the command itself. Each variant is boxed, since what it holds differs in
    /// size by hundreds of bytes from one platform to another.
    Here(Box<Running>),
    /// A member runs it, through this node.
    Member(Box<(RunInput, RunOutput)>),
}

/// What an open `run/new` holds: the `run/` it is in, and the number of the run it started.
pub(crate) struct NewHandle {
    scope: Scope,
    started: tokio::sync::Mutex<Option<u64>>,
}

/// An open file of a run: while it is, the run's directory stays.
pub(crate) struct FileHandle {
    run: Arc<Run>,
    file: RunFile,
    /// Whether it is `stdin`, opened to write.
    writer: bool,
    runs: Weak<Inner>,
}

/// What an open file in a `run/` holds.
pub(crate) enum Handle {
    New(NewHandle),
    File(FileHandle),
}

impl NewHandle {
    /// The `run/` this `new` is in.
    pub(crate) fn scope(&self) -> Scope {
        self.scope
    }
}

impl TreeRuns {
    /// No runs yet, for the node `this` started with `config`.
    pub(crate) fn new(config: Config, this: NodeId) -> Self {
        Self {
            inner: Arc::new(Inner {
                keep: config.run_keep,
                config,
                this,
                dirs: Mutex::default(),
            }),
        }
    }

    /// The numbers of the runs in `scope`'s `run/`, in order.
    pub(crate) fn numbers(&self, scope: Scope) -> Vec<u64> {
        self.inner.prune();
        let dirs = self.inner.dirs.lock().expect("runs lock");
        dirs.get(&scope)
            .map_or_default(|dir| dir.runs.keys().copied().collect())
    }

    /// Run `number` of `scope`'s `run/`, if it is there.
    fn run(&self, scope: Scope, number: u64) -> Option<Arc<Run>> {
        self.inner.prune();
        let dirs = self.inner.dirs.lock().expect("runs lock");
        dirs.get(&scope)?.runs.get(&number).cloned()
    }

    /// Whether run `number` of `scope`'s `run/` is there.
    pub(crate) fn contains(&self, scope: Scope, number: u64) -> bool {
        self.run(scope, number).is_some()
    }

    /// Open `scope`'s `run/new`.
    pub(crate) fn open_new(scope: Scope) -> Handle {
        Handle::New(NewHandle {
            scope,
            started: tokio::sync::Mutex::new(None),
        })
    }

    /// Open `file` of run `number` in `scope`'s `run/` for `access`, if the run is there.
    pub(crate) fn open_file(
        &self,
        scope: Scope,
        number: u64,
        file: RunFile,
        access: Access,
    ) -> Option<Handle> {
        let run = self.run(scope, number)?;
        let writer = file == RunFile::Stdin && access.write;
        {
            let mut state = run.state.lock().expect("run lock");
            state.open += 1;
            state.idle_since = None;
            if writer {
                state.writers += 1;
            }
        }
        Some(Handle::File(FileHandle {
            run,
            file,
            writer,
            runs: Arc::downgrade(&self.inner),
        }))
    }

    /// The size of `file` of run `number` in `scope`'s `run/` now.
    pub(crate) fn len(&self, scope: Scope, number: u64, file: RunFile) -> Option<u64> {
        let run = self.run(scope, number)?;
        Some(run.len(file))
    }

    /// The size of the open file `handle` now.
    pub(crate) fn size(handle: &Handle) -> u64 {
        match handle {
            Handle::New(_) => 0,
            Handle::File(handle) => handle.run.len(handle.file),
        }
    }

    /// Read at most `count` bytes of the open file `handle` from `offset`: see
    /// [the module](self#a-runs-files).
    pub(crate) async fn read(&self, handle: &Handle, offset: u64, count: u32) -> Vec<u8> {
        let text = match handle {
            Handle::New(new) => match *new.started.lock().await {
                Some(number) => format!("{number}\n").into_bytes(),
                None => Vec::new(),
            },
            Handle::File(handle) => return handle.run.read(handle.file, offset, count).await,
        };
        slice(&text, offset, count)
    }

    /// Write `data` to the open file `handle`: start a run, for `run/new`, with `resources` for
    /// the root's, or pass it on to the command, for `stdin`.
    pub(crate) async fn write(
        &self,
        handle: &Handle,
        data: Vec<u8>,
        resources: Option<Resources>,
    ) -> Result<u32, u32> {
        match handle {
            Handle::New(new) => {
                let mut started = new.started.lock().await;
                if started.is_some() {
                    return Err(EINVAL);
                }
                let request = parse_request(&data, new.scope)?;
                let number = Arc::clone(&self.inner)
                    .start(new.scope, request, resources)
                    .await?;
                *started = Some(number);
                Ok(u32::try_from(data.len()).expect("a write is under 4 GiB"))
            }
            Handle::File(handle) if handle.writer => handle.run.write_stdin(data).await,
            Handle::File(_) => Err(EACCES),
        }
    }
}

impl Inner {
    /// Start `request` through `scope`'s `run/`, and its number there.
    async fn start(
        self: Arc<Self>,
        scope: Scope,
        request: Request,
        resources: Option<Resources>,
    ) -> Result<u64, u32> {
        let command: Vec<Vec<u8>> = request
            .command
            .into_iter()
            .map(String::into_bytes)
            .collect();
        let (node, started) = match scope {
            Scope::Member(node) => {
                let started = self
                    .on_member(node, command)
                    .await
                    .map_err(|err| start_errno(&err))?;
                (node, started)
            }
            Scope::Anywhere => {
                let resources = resources.ok_or(EIO)?;
                let places = places(&request.needs, &resources);
                match places.first() {
                    None => return Err(ENOSPC),
                    Some(Place::Here) => (self.this, here(&command)?),
                    Some(Place::Member(_)) => {
                        let members: Vec<NodeId> = places
                            .iter()
                            .filter_map(|place| match place {
                                Place::Member(node) => Some(*node),
                                Place::Here => None,
                            })
                            .collect();
                        self.on_first_member(&members, command).await?
                    }
                }
            }
        };
        Ok(self.register(scope, node, started))
    }

    /// Start `command` on the first of `members` that takes it, as `noos run` without a node ID
    /// does: one that can't be reached or doesn't accept it is passed over while there is another.
    async fn on_first_member(
        &self,
        members: &[NodeId],
        command: Vec<Vec<u8>>,
    ) -> Result<(NodeId, Started), u32> {
        for (at, node) in members.iter().copied().enumerate() {
            match self.on_member(node, command.clone()).await {
                Ok(started) => return Ok((node, started)),
                Err(err) if tries_next(&err) && at + 1 < members.len() => {}
                Err(err) => return Err(start_errno(&err)),
            }
        }
        Err(ENOSPC)
    }

    /// Start `command` on the member `node`, asking this node on its own socket, as `noos run
    /// <NODE_ID>` does.
    async fn on_member(&self, node: NodeId, command: Vec<Vec<u8>>) -> Result<Started, Error> {
        let client = Client::connect(&self.config).await?;
        let (input, output) = client.run(node, command).await?;
        Ok(Started::Member(Box::new((input, output))))
    }

    /// Keep a run that started on `node` in `scope`'s `run/`, start carrying it, and return its
    /// number there.
    fn register(self: &Arc<Self>, scope: Scope, node: NodeId, started: Started) -> u64 {
        let (stdin, fed) = mpsc::unbounded_channel();
        let run = Arc::new(Run {
            node,
            state: Mutex::default(),
            changed: watch::Sender::new(0),
            stdin,
            driver: Mutex::new(None),
        });
        let driver = tokio::spawn(drive(Arc::clone(&run), started, fed, Arc::downgrade(self)));
        *run.driver.lock().expect("driver lock") = Some(driver);

        let mut dirs = self.dirs.lock().expect("runs lock");
        let dir = dirs.entry(scope).or_default();
        dir.last += 1;
        dir.runs.insert(dir.last, run);
        dir.last
    }

    /// Let the runs go whose command ended and whose files have all been closed for `keep`.
    fn prune(&self) {
        let mut dirs = self.dirs.lock().expect("runs lock");
        for dir in dirs.values_mut() {
            dir.runs.retain(|_, run| {
                let state = run.state.lock().expect("run lock");
                state
                    .idle_since
                    .is_none_or(|since| since.elapsed() < self.keep)
            });
        }
    }
}

impl Drop for Inner {
    /// The node stops: so do the commands it carries.
    fn drop(&mut self) {
        let dirs = self.dirs.get_mut().expect("runs lock");
        for dir in dirs.values() {
            for run in dir.runs.values() {
                if let Some(driver) = run.driver.lock().expect("driver lock").take() {
                    driver.abort();
                }
            }
        }
    }
}

/// Start `command` on this node, in the home folder of the user it runs as, with its environment.
fn here(command: &[Vec<u8>]) -> Result<Started, u32> {
    let child = crate::run::start(command, None).ok_or(EIO)?;
    Ok(Started::Here(Box::new(Running::new(child, None))))
}

/// At most `count` bytes of `bytes` from `offset`.
fn slice(bytes: &[u8], offset: u64, count: u32) -> Vec<u8> {
    let start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(bytes.len());
    let end = start.saturating_add(count as usize).min(bytes.len());
    bytes[start..end].to_vec()
}

impl Run {
    /// What the short `file`, `node`, `status` or `stdin`, reads, from `state`; nothing for
    /// `stdout` and `stderr`, which are never copied whole: see [`Run::len`] and [`Run::read`].
    fn short(node: NodeId, state: &State, file: RunFile) -> Vec<u8> {
        match file {
            RunFile::Node => format!("{node}\n").into_bytes(),
            RunFile::Status => state
                .code
                .map_or_default(|code| format!("{code}\n").into_bytes()),
            RunFile::Stdout | RunFile::Stderr | RunFile::Stdin => Vec::new(),
        }
    }

    /// The size of `file` now.
    fn len(&self, file: RunFile) -> u64 {
        let state = self.state.lock().expect("run lock");
        match file {
            RunFile::Stdout => state.stdout.len() as u64,
            RunFile::Stderr => state.stderr.len() as u64,
            file => Self::short(self.node, &state, file).len() as u64,
        }
    }

    /// Read `file` from `offset`: `stdout` and `stderr` wait at their end until more arrives or
    /// the command ends, and `status` until the command ends.
    async fn read(&self, file: RunFile, offset: u64, count: u32) -> Vec<u8> {
        let mut changed = self.changed.subscribe();
        loop {
            {
                let state = self.state.lock().expect("run lock");
                let at = usize::try_from(offset).unwrap_or(usize::MAX);
                let ready = match file {
                    RunFile::Stdout => at < state.stdout.len() || state.code.is_some(),
                    RunFile::Stderr => at < state.stderr.len() || state.code.is_some(),
                    RunFile::Status => state.code.is_some(),
                    RunFile::Node | RunFile::Stdin => true,
                };
                // Only what is asked for is copied, so reading a long output a piece at a time
                // costs what it reads.
                if ready {
                    return match file {
                        RunFile::Stdout => slice(&state.stdout, offset, count),
                        RunFile::Stderr => slice(&state.stderr, offset, count),
                        file => slice(&Self::short(self.node, &state, file), offset, count),
                    };
                }
            }
            if changed.changed().await.is_err() {
                return Vec::new();
            }
        }
    }

    /// Pass `data` on to the command's stdin, once it has been: `EPIPE` once that is closed or
    /// the command ended.
    async fn write_stdin(&self, data: Vec<u8>) -> Result<u32, u32> {
        if self.state.lock().expect("run lock").stdin_closed {
            return Err(EPIPE);
        }
        let count = u32::try_from(data.len()).expect("a write is under 4 GiB");
        if data.is_empty() {
            return Ok(0);
        }
        let (passed, done) = oneshot::channel();
        self.stdin
            .send(Stdin::Bytes(data, passed))
            .map_err(|_| EPIPE)?;
        match done.await {
            Ok(true) => Ok(count),
            _ => Err(EPIPE),
        }
    }

    /// Change the state, and wake the reads that wait.
    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().expect("run lock"));
        self.changed.send_modify(|count| *count += 1);
    }

    /// The command ended, with `code`: its directory goes `keep` after nothing in it is open.
    fn ended(&self, code: i32, runs: &Weak<Inner>) {
        let mut idle = false;
        self.change(|state| {
            state.code = Some(code);
            if state.open == 0 {
                state.idle_since = Some(Instant::now());
                idle = true;
            }
        });
        if idle {
            prune_later(runs);
        }
    }
}

/// Let the runs that are due go once `keep` has passed, if the node still runs.
fn prune_later(runs: &Weak<Inner>) {
    let Some(keep) = runs.upgrade().map(|runs| runs.keep) else {
        return;
    };
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let runs = Weak::clone(runs);
    runtime.spawn(async move {
        tokio::time::sleep(keep + Duration::from_millis(10)).await;
        if let Some(runs) = runs.upgrade() {
            runs.prune();
        }
    });
}

impl Drop for FileHandle {
    /// Closed: the last `stdin` closed closes the command's stdin, and the last file closed after
    /// the command ended starts the wait before the directory goes.
    fn drop(&mut self) {
        let mut idle = false;
        let mut end_stdin = false;
        self.run.change(|state| {
            state.open = state.open.saturating_sub(1);
            if self.writer {
                state.writers = state.writers.saturating_sub(1);
                if state.writers == 0 && !state.stdin_closed {
                    state.stdin_closed = true;
                    end_stdin = true;
                }
            }
            if state.open == 0 && state.code.is_some() {
                state.idle_since = Some(Instant::now());
                idle = true;
            }
        });
        if end_stdin {
            let _ = self.run.stdin.send(Stdin::End);
        }
        if idle {
            prune_later(&self.runs);
        }
    }
}

/// Carry a run until its command ends, then say how it ended.
async fn drive(
    run: Arc<Run>,
    started: Started,
    mut fed: mpsc::UnboundedReceiver<Stdin>,
    runs: Weak<Inner>,
) {
    let code = match started {
        Started::Here(running) => drive_here(&run, *running, &mut fed).await,
        Started::Member(member) => {
            let (input, output) = *member;
            drive_member(&run, input, output, &mut fed).await
        }
    };
    run.ended(code, &runs);
}

/// Carry a command this node runs: its stdin from `fed`, its output into `run`, until it ends and
/// all its output is read. Its exit code, as `noos run` gives it.
async fn drive_here(
    run: &Run,
    mut running: Running,
    fed: &mut mpsc::UnboundedReceiver<Stdin>,
) -> i32 {
    let stdin = running.child.stdin.take();
    let stdout = running.child.stdout.take();
    let stderr = running.child.stderr.take();

    let feeding = async {
        let mut stdin = stdin;
        while let Some(item) = fed.recv().await {
            match item {
                Stdin::Bytes(bytes, passed) => {
                    let written = match &mut stdin {
                        Some(pipe) => write_pipe(pipe, &bytes).await,
                        None => false,
                    };
                    let _ = passed.send(written);
                }
                Stdin::End => stdin = None,
            }
        }
        std::future::pending::<()>().await;
    };
    let ended = async {
        let ((), (), status) = tokio::join!(
            collect(run, stdout, RunFile::Stdout),
            collect(run, stderr, RunFile::Stderr),
            running.child.wait(),
        );
        match status {
            Ok(status) => crate::run::exit_code(status),
            Err(_) => RUN_FAILURE,
        }
    };

    tokio::select! {
        () = feeding => RUN_FAILURE,
        code = ended => code,
    }
}

/// Write all of `bytes` to the command's stdin, and whether that worked.
async fn write_pipe(pipe: &mut ChildStdin, bytes: &[u8]) -> bool {
    pipe.write_all(bytes).await.is_ok() && pipe.flush().await.is_ok()
}

/// Keep what `from` gives as `file` of `run`, until it ends.
async fn collect<R: AsyncRead + Unpin>(run: &Run, from: Option<R>, file: RunFile) {
    let Some(mut from) = from else {
        return;
    };
    let mut chunk = vec![0; CHUNK];
    loop {
        let read = match from.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        run.change(|state| match file {
            RunFile::Stderr => state.stderr.extend_from_slice(&chunk[..read]),
            _ => state.stdout.extend_from_slice(&chunk[..read]),
        });
    }
}

/// Carry a command a member runs: its stdin from `fed`, its output into `run`, until it ends. Its
/// exit code, or [`RUN_FAILURE`] when the run is lost.
async fn drive_member(
    run: &Run,
    mut input: RunInput,
    mut output: RunOutput,
    fed: &mut mpsc::UnboundedReceiver<Stdin>,
) -> i32 {
    let feeding = async {
        let mut closed = false;
        while let Some(item) = fed.recv().await {
            match item {
                Stdin::Bytes(bytes, passed) => {
                    let written = !closed && input.stdin(&bytes).await.is_ok();
                    let _ = passed.send(written);
                }
                Stdin::End => {
                    closed = true;
                    let _ = input.end_stdin().await;
                }
            }
        }
        // Kept until the run is over: both halves gone is a run stopped.
        std::future::pending::<()>().await;
    };
    let reading = async {
        loop {
            match output.next().await {
                Ok(RunEvent::Stdout(bytes)) => {
                    run.change(|state| state.stdout.extend_from_slice(&bytes));
                }
                Ok(RunEvent::Stderr(bytes)) => {
                    run.change(|state| state.stderr.extend_from_slice(&bytes));
                }
                Ok(RunEvent::Exited(code)) => return code,
                Ok(RunEvent::Kept { .. }) => (),
                Ok(RunEvent::Lost) | Err(_) => return RUN_FAILURE,
            }
        }
    };

    tokio::select! {
        () = feeding => RUN_FAILURE,
        code = reading => code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(command: &[&str], needs: Needs) -> Request {
        Request {
            command: command.iter().map(|arg| (*arg).to_owned()).collect(),
            needs,
        }
    }

    #[test]
    fn a_request_is_one_json_line_with_a_command() {
        let member = Scope::Member(NodeId::from(iroh::SecretKey::from_bytes(&[1; 32]).public()));
        for scope in [Scope::Anywhere, member] {
            assert_eq!(
                parse_request(b"{\"command\":[\"ls\",\"-l\"]}\n", scope),
                Ok(request(&["ls", "-l"], Needs::default()))
            );
            assert_eq!(
                parse_request(b"{\"command\":[\"ls\"]}", scope),
                Ok(request(&["ls"], Needs::default()))
            );
        }
        assert_eq!(
            parse_request(
                br#"{"command":["train"],"cpus":4,"memory":"16GiB","gpu_memory":"8GiB"}"#,
                Scope::Anywhere
            ),
            Ok(request(
                &["train"],
                Needs {
                    cpus: Some(4),
                    memory: Some(16 << 30),
                    gpu_memory: Some(8 << 30),
                }
            ))
        );
        for refused in [
            &br#"{"command":["train"],"cpus":4}"#[..],
            br#"{"command":["train"],"memory":"1GiB"}"#,
            br#"{"command":["train"],"gpu_memory":"1GiB"}"#,
        ] {
            assert_eq!(parse_request(refused, member), Err(EINVAL));
        }
        for refused in [
            &b""[..],
            b"\n",
            b"{\"command\":[\"ls\"]}\n\n",
            b"{\"command\":\n[\"ls\"]}",
            b"[\"ls\"]",
            b"{\"command\":[]}",
            b"{\"command\":[\"ls\",null]}",
            b"{\"command\":[\"ls\"],\"cpus\":0}",
            b"{\"command\":[\"ls\"],\"cpus\":2.0}",
            b"{\"command\":[\"ls\"],\"memory\":\"16G\"}",
            b"{\"command\":[\"ls\"],\"env\":{}}",
            b"\xff",
        ] {
            assert_eq!(
                parse_request(refused, Scope::Anywhere),
                Err(EINVAL),
                "{}",
                String::from_utf8_lossy(refused)
            );
        }
    }
}
