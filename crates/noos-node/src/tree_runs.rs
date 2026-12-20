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

const RUN_FAILURE: i32 = 255;

const CHUNK: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Scope {
    Anywhere,
    Member(NodeId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunFile {
    Node,
    Status,
    Stderr,
    Stdin,
    Stdout,
}

impl RunFile {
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

    pub(crate) fn mode(self) -> u32 {
        match self {
            RunFile::Stdin => 0o222,
            _ => 0o444,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) command: Vec<String>,
    pub(crate) needs: Needs,
}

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

fn size(value: &serde_json::Value) -> Result<u64, u32> {
    let text = value.as_str().ok_or(EINVAL)?;
    parse_size(text).map_err(|_| EINVAL)
}

fn start_errno(err: &Error) -> u32 {
    match err {
        Error::Unreachable { .. } | Error::Timeout { .. } => EHOSTUNREACH,
        Error::Rejected { .. } | Error::DoesNotAcceptRuns { .. } => EACCES,
        _ => EIO,
    }
}

pub(crate) struct TreeRuns {
    inner: Arc<Inner>,
}

struct Inner {
    config: Config,
    this: NodeId,
    keep: Duration,
    dirs: Mutex<HashMap<Scope, Dir>>,
}

#[derive(Default)]
struct Dir {
    last: u64,
    runs: BTreeMap<u64, Arc<Run>>,
}

pub(crate) struct Run {
    node: NodeId,
    state: Mutex<State>,
    changed: watch::Sender<u64>,
    stdin: mpsc::UnboundedSender<Stdin>,
    driver: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Default)]
struct State {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    code: Option<i32>,
    open: usize,
    writers: usize,
    stdin_closed: bool,
    idle_since: Option<Instant>,
}

enum Stdin {
    Bytes(Vec<u8>, oneshot::Sender<bool>),
    End,
}

enum Started {
    Here(Box<Running>),
    Member(Box<(RunInput, RunOutput)>),
}

pub(crate) struct NewHandle {
    scope: Scope,
    started: tokio::sync::Mutex<Option<u64>>,
}

pub(crate) struct FileHandle {
    run: Arc<Run>,
    file: RunFile,
    writer: bool,
    runs: Weak<Inner>,
}

pub(crate) enum Handle {
    New(NewHandle),
    File(FileHandle),
}

impl NewHandle {
    pub(crate) fn scope(&self) -> Scope {
        self.scope
    }
}

impl TreeRuns {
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

    pub(crate) fn numbers(&self, scope: Scope) -> Vec<u64> {
        self.inner.prune();
        let dirs = self.inner.dirs.lock().expect("runs lock");
        dirs.get(&scope)
            .map_or_default(|dir| dir.runs.keys().copied().collect())
    }

    fn run(&self, scope: Scope, number: u64) -> Option<Arc<Run>> {
        self.inner.prune();
        let dirs = self.inner.dirs.lock().expect("runs lock");
        dirs.get(&scope)?.runs.get(&number).cloned()
    }

    pub(crate) fn contains(&self, scope: Scope, number: u64) -> bool {
        self.run(scope, number).is_some()
    }

    pub(crate) fn open_new(scope: Scope) -> Handle {
        Handle::New(NewHandle {
            scope,
            started: tokio::sync::Mutex::new(None),
        })
    }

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

    pub(crate) fn len(&self, scope: Scope, number: u64, file: RunFile) -> Option<u64> {
        let run = self.run(scope, number)?;
        Some(run.len(file))
    }

    pub(crate) fn size(handle: &Handle) -> u64 {
        match handle {
            Handle::New(_) => 0,
            Handle::File(handle) => handle.run.len(handle.file),
        }
    }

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

    async fn on_member(&self, node: NodeId, command: Vec<Vec<u8>>) -> Result<Started, Error> {
        let client = Client::connect(&self.config).await?;
        let (input, output) = client.run(node, command).await?;
        Ok(Started::Member(Box::new((input, output))))
    }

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

fn here(command: &[Vec<u8>]) -> Result<Started, u32> {
    let child = crate::run::start(command, None).ok_or(EIO)?;
    Ok(Started::Here(Box::new(Running::new(child, None))))
}

fn slice(bytes: &[u8], offset: u64, count: u32) -> Vec<u8> {
    let start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(bytes.len());
    let end = start.saturating_add(count as usize).min(bytes.len());
    bytes[start..end].to_vec()
}

impl Run {
    fn short(node: NodeId, state: &State, file: RunFile) -> Vec<u8> {
        match file {
            RunFile::Node => format!("{node}\n").into_bytes(),
            RunFile::Status => state
                .code
                .map_or_default(|code| format!("{code}\n").into_bytes()),
            RunFile::Stdout | RunFile::Stderr | RunFile::Stdin => Vec::new(),
        }
    }

    fn len(&self, file: RunFile) -> u64 {
        let state = self.state.lock().expect("run lock");
        match file {
            RunFile::Stdout => state.stdout.len() as u64,
            RunFile::Stderr => state.stderr.len() as u64,
            file => Self::short(self.node, &state, file).len() as u64,
        }
    }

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

    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().expect("run lock"));
        self.changed.send_modify(|count| *count += 1);
    }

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

async fn write_pipe(pipe: &mut ChildStdin, bytes: &[u8]) -> bool {
    pipe.write_all(bytes).await.is_ok() && pipe.flush().await.is_ok()
}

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
