//! Commands run on the network through the 9P file tree a node serves: the root's `run/`, where
//! noos chooses the node as `noos run` without a node ID does, and each member's
//! `nodes/<NODE_ID>/run/`, which runs on that member as `noos run <NODE_ID>` does.
//!
//! A run starts when a JSON line is written to a `run/new`, and the same open then reads the run's
//! number. Its files are in `run/<N>/`. The command is `noos-test-run` (see `tests/stub/run.rs`),
//! so every platform runs the same program.

use std::{
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};

use noos_node::{Config, NodeId};
use tempfile::TempDir;

use crate::{
    common::{LocalNode, Noos, STRANGER_HEX, node_id, seed_network, test_run_program, wait_until},
    ninep::{
        Client, EACCES, EHOSTUNREACH, EINVAL, EIO, ENOENT, ENOSPC, EPIPE, Error, O_RDONLY, O_RDWR,
        O_TRUNC, O_WRONLY,
    },
    run::{MEMBER_VALUE, MEMBER_VAR, Pair},
};

/// The names at the root, in the order a directory lists them: by name.
const ROOT: [&str; 6] = ["network", "nodes", "resources", "run", "self", "version"];

/// The files in each `run/<N>/`, in the order the directory lists them.
const RUN_FILES: [&str; 5] = ["node", "status", "stderr", "stdin", "stdout"];

/// The variable that sets how long a run's directory stays once its command ended and nothing in
/// it is open, in seconds, for tests.
const KEEP_VAR: &str = "NOOS_TEST_RUN_KEEP";

/// How long a test waits for a read it expects to wait, to show it does.
const STILL_WAITING: Duration = Duration::from_millis(700);

/// How long a node may take to first measure its usage, 10 seconds after it starts, and a little
/// for the tools it measures with, which are slow on a busy machine.
const MEASURED_WITHIN: Duration = Duration::from_secs(30);

/// How long a read that should end once something happens may take after it.
const ANSWERED_WITHIN: Duration = Duration::from_secs(15);

/// A client of the tree the node in `config` serves.
fn tree(config: &Config) -> Client {
    Client::connect(&config.tree_path())
        .unwrap_or_else(|err| panic!("no tree served on {}: {err}", config.tree_path().display()))
}

/// The command `noos-test-run <steps>`, as a request's `command` holds it.
fn command(steps: &[&str]) -> Vec<String> {
    let mut command = vec![test_run_program().to_string_lossy().into_owned()];
    command.extend(steps.iter().map(|step| (*step).to_owned()));
    command
}

/// The line that asks for `noos-test-run <steps>`, with nothing else.
fn request(steps: &[&str]) -> String {
    format!("{}\n", serde_json::json!({ "command": command(steps) }))
}

/// Start a run by writing `line` to `<dir>/new`, and read back what the same open reads: the
/// run's number and a newline.
fn start(client: &mut Client, dir: &str, line: &str) -> Result<String, Error> {
    let fid = client.open(&format!("{dir}/new"), O_RDWR)?;
    let started = client.write_fid(fid, line.as_bytes()).and_then(|written| {
        assert_eq!(written as usize, line.len(), "the whole line was taken");
        client.read_fid(fid)
    });
    client.clunk(fid)?;
    Ok(String::from_utf8(started?).expect("a UTF-8 number"))
}

/// [`start`], which must work: the run's number.
#[track_caller]
fn started(client: &mut Client, dir: &str, line: &str) -> u64 {
    let read = start(client, dir, line).unwrap_or_else(|err| panic!("start {line:?}: {err}"));
    let number = read
        .strip_suffix('\n')
        .unwrap_or_else(|| panic!("{read:?} ends in a newline"));
    number
        .parse()
        .unwrap_or_else(|_| panic!("{read:?} is a number"))
}

/// What `<dir>/<run>/<file>` reads, as text: for `stdout`, `stderr` and `status`, once the
/// command ended.
fn read_run(client: &mut Client, dir: &str, run: u64, file: &str) -> String {
    client
        .read_text(&format!("{dir}/{run}/{file}"))
        .unwrap_or_else(|err| panic!("read {dir}/{run}/{file}: {err}"))
}

/// `request` failed with `errno`.
#[track_caller]
fn assert_errno<T: std::fmt::Debug>(request: Result<T, Error>, errno: u32, what: &str) {
    match request {
        Err(Error::Errno(got)) => assert_eq!(got, errno, "{what}"),
        other => panic!("{what}: expected errno {errno}, got {other:?}"),
    }
}

/// Whether `a` and `b` are the same folder.
fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// A started node in no network, in a data folder of its own, with `vars` set for it.
fn alone(vars: &[(&str, &str)]) -> Noos {
    let mut noos = Noos::new();
    for (name, value) in vars {
        noos.env(name, value);
    }
    noos.arg("start").assert().success().stdout("").stderr("");
    noos
}

/// Run `read` on a thread of its own, on a client of its own, and give what it read once it
/// returns.
fn in_background<T: Send + 'static>(
    config: &Config,
    read: impl FnOnce(&mut Client) -> T + Send + 'static,
) -> mpsc::Receiver<T> {
    let mut client = tree(config);
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(read(&mut client));
    });
    result
}

/// A file a `wait` step of `noos-test-run` waits for, not there yet.
fn signal_file(dir: &TempDir, name: &str) -> String {
    dir.path()
        .join(name)
        .to_str()
        .expect("a UTF-8 path")
        .to_owned()
}

/// The root has `run/`, and so does each member's directory, each holding `new` and, once a run
/// started through it, the run's directory; this node's own directory has none.
#[test]
fn the_root_and_each_member_have_a_run_directory() {
    let pair = Pair::start();
    let (here, there) = (pair.here_id, pair.there_id);
    let mut client = tree(pair.here.config());

    assert_eq!(client.list("").unwrap(), ROOT);
    assert_eq!(client.list("run").unwrap(), ["new"]);
    assert_eq!(
        client.list(&format!("nodes/{there}")).unwrap(),
        ["ping", "resources", "run"]
    );
    assert_eq!(client.list(&format!("nodes/{there}/run")).unwrap(), ["new"]);
    assert_eq!(
        client.list(&format!("nodes/{here}")).unwrap(),
        ["exposed", "resources"]
    );
    assert_errno(
        client.walk(&format!("nodes/{here}/run")),
        ENOENT,
        "this node's run/",
    );

    let run = started(&mut client, "run", &request(&["out", "hi"]));
    let member_run = started(
        &mut client,
        &format!("nodes/{there}/run"),
        &request(&["out", "hi"]),
    );
    assert_eq!(client.list("run").unwrap(), [run.to_string(), "new".into()]);
    assert_eq!(
        client.list(&format!("nodes/{there}/run")).unwrap(),
        [member_run.to_string(), "new".into()]
    );
    for dir in ["run".to_owned(), format!("nodes/{there}/run")] {
        assert_eq!(client.list(&format!("{dir}/1")).unwrap(), RUN_FILES);

        // `new` and `stdin` take writes, and the rest are read-only, as everything else is.
        let mode = |client: &mut Client, path: &str| client.getattr(path).unwrap().mode;
        assert_eq!(mode(&mut client, &dir), 0o040_555);
        assert_eq!(mode(&mut client, &format!("{dir}/new")), 0o100_666);
        assert_eq!(mode(&mut client, &format!("{dir}/1")), 0o040_555);
        assert_eq!(mode(&mut client, &format!("{dir}/1/stdin")), 0o100_222);
        for file in ["node", "status", "stderr", "stdout"] {
            assert_eq!(mode(&mut client, &format!("{dir}/1/{file}")), 0o100_444);
        }
    }
}

/// Writing one JSON line to `run/new` starts a run, and the same open then reads its number and a
/// newline; `cpus`, `memory` and `gpu_memory` are taken in the root's, and the line's newline may
/// be left out. Before a line is written, `new` reads nothing.
#[test]
fn writing_a_request_to_new_starts_a_run_and_reads_its_number() {
    let noos = alone(&[]);
    let mut client = tree(noos.config());

    let fid = client.open("run/new", O_RDWR).unwrap();
    assert_eq!(client.read_fid(fid).unwrap(), b"", "nothing before a run");
    let line = request(&["out", "first"]);
    assert_eq!(
        client.write_fid(fid, line.as_bytes()).unwrap() as usize,
        line.len()
    );
    assert_eq!(client.read_fid(fid).unwrap(), b"1\n");
    client.clunk(fid).unwrap();
    assert_eq!(read_run(&mut client, "run", 1, "stdout"), "first\n");

    let without_newline = request(&["out", "second"]).trim_end().to_owned();
    assert_eq!(start(&mut client, "run", &without_newline).unwrap(), "2\n");
    assert_eq!(read_run(&mut client, "run", 2, "stdout"), "second\n");

    // A node knows its free memory once it has measured it, 10 seconds after it starts; until
    // then nothing fits a requirement. Measuring may take its tools a few seconds more.
    let with_needs = |needs: serde_json::Value| {
        let mut object = serde_json::json!({ "command": command(&["out", "third"]) });
        for (key, value) in needs.as_object().expect("an object") {
            object[key] = value.clone();
        }
        format!("{object}\n")
    };
    let deadline = Instant::now() + MEASURED_WITHIN;
    let number = loop {
        match start(
            &mut client,
            "run",
            &with_needs(serde_json::json!({ "memory": "1KiB" })),
        ) {
            Ok(read) => break read,
            Err(Error::Errno(ENOSPC)) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(err) => panic!("a run needing 1KiB of memory: {err}"),
        }
    };
    assert_eq!(number, "3\n");
    // Whether a thread is free depends on how busy the machine is, so a run that needs one may
    // find no room; either way, the request is taken.
    let needs = serde_json::json!({ "cpus": 1, "memory": "1KiB", "gpu_memory": "1KiB" });
    match start(&mut client, "run", &with_needs(needs)) {
        Ok(read) => assert_eq!(read, "4\n"),
        Err(Error::Errno(ENOSPC)) => (),
        Err(err) => panic!("a run with every requirement: {err}"),
    }
    assert_eq!(read_run(&mut client, "run", 3, "stdout"), "third\n");
}

/// A run from the root's `run/new` with no requirements runs where `noos run` would: on this
/// node, which always fits, in the home folder of the user it runs as, with its environment.
#[test]
fn a_run_from_the_root_runs_here_in_the_home_of_the_nodes_user() {
    let here_home = tempfile::tempdir().expect("the home of here's user");
    let here_path = here_home.path().to_owned();
    let pair = Pair::joined_with(|here| {
        here.env("HOME", &here_path)
            .env("NOOS_TEST_RUN_HERE", "set on here's node");
    });
    let mut client = tree(pair.here.config());

    let run = started(
        &mut client,
        "run",
        &request(&["cwd", "env", "NOOS_TEST_RUN_HERE"]),
    );

    assert_eq!(
        read_run(&mut client, "run", run, "node"),
        format!("{}\n", pair.here_id)
    );
    let stdout = read_run(&mut client, "run", run, "stdout");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    assert!(
        same_dir(Path::new(lines[0]), here_home.path()),
        "ran in {}",
        lines[0]
    );
    assert_eq!(lines[1], "set on here's node");
    assert_eq!(read_run(&mut client, "run", run, "status"), "0\n");
    // Nothing for a member's log: the member wasn't asked.
    assert_eq!(pair.there_log(), Vec::<String>::new());
}

/// A run from a member's `run/new` runs on that member, as `noos run <NODE_ID>` would: in the home
/// folder of the user its node runs as, with its node's environment, and in its `runs.log`.
#[test]
fn a_run_from_a_member_runs_on_that_member() {
    let pair = Pair::start();
    let dir = format!("nodes/{}/run", pair.there_id);
    let mut client = tree(pair.here.config());

    let run = started(&mut client, &dir, &request(&["cwd", "env", MEMBER_VAR]));

    assert_eq!(
        read_run(&mut client, &dir, run, "node"),
        format!("{}\n", pair.there_id)
    );
    let stdout = read_run(&mut client, &dir, run, "stdout");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    assert!(
        same_dir(Path::new(lines[0]), pair.there_home.path()),
        "ran in {}",
        lines[0]
    );
    assert_eq!(lines[1], MEMBER_VALUE);
    assert_eq!(read_run(&mut client, &dir, run, "status"), "0\n");
    let here = pair.here_id.to_string();
    let log = pair.there_log();
    assert!(
        log.iter().any(|line| line.split(' ').nth(1) == Some(&here)
            && line.split(' ').nth(2) == Some("started")),
        "{log:?}"
    );
}

/// Runs are numbered from 1 in each `run/`, apart, and from 1 again once the node restarts.
#[test]
fn runs_are_numbered_from_1_in_each_run_directory_until_the_node_restarts() {
    let mut pair = Pair::start();
    let member = format!("nodes/{}/run", pair.there_id);
    let mut client = tree(pair.here.config());
    let line = request(&["out", "hi"]);

    assert_eq!(started(&mut client, "run", &line), 1);
    assert_eq!(started(&mut client, "run", &line), 2);
    assert_eq!(started(&mut client, &member, &line), 1);
    assert_eq!(started(&mut client, "run", &line), 3);
    assert_eq!(started(&mut client, &member, &line), 2);
    drop(client);

    pair.here.reset_args().arg("stop").assert().success();
    pair.here.reset_args().arg("start").assert().success();
    let mut client = tree(pair.here.config());
    assert_eq!(client.list("run").unwrap(), ["new"]);
    assert_eq!(client.list(&member).unwrap(), ["new"]);
    assert_eq!(started(&mut client, "run", &line), 1);
    assert_eq!(started(&mut client, &member, &line), 1);
}

/// Writes to `stdin` go to the command's standard input, which closes once the last open handle
/// to `stdin` does; after that, a write fails with `EPIPE`.
#[test]
fn stdin_takes_writes_until_its_last_handle_closes() {
    let noos = alone(&[]);
    let mut client = tree(noos.config());
    let run = started(&mut client, "run", &request(&["cat", "out", "end"]));
    let stdin = format!("run/{run}/stdin");

    let first = client.open(&stdin, O_WRONLY).unwrap();
    let second = client.open(&stdin, O_WRONLY).unwrap();
    assert_eq!(client.write_fid(first, b"one\n").unwrap(), 4);
    client.clunk(first).unwrap();

    let stdout = client.open(&format!("run/{run}/stdout"), O_RDONLY).unwrap();
    assert_eq!(client.read_at(stdout, 0, 4096).unwrap(), b"one\n");
    std::thread::sleep(STILL_WAITING);
    // One handle is still open, so the command still reads, and hasn't ended.
    assert_eq!(
        client.getattr(&format!("run/{run}/status")).unwrap().size,
        0
    );

    assert_eq!(client.write_fid(second, b"two\n").unwrap(), 4);
    client.clunk(second).unwrap();

    assert_eq!(read_run(&mut client, "run", run, "status"), "0\n");
    assert_eq!(client.read_fid(stdout).unwrap(), b"one\ntwo\nend\n");
    client.clunk(stdout).unwrap();

    let again = client.open(&stdin, O_WRONLY).unwrap();
    assert_errno(
        client.write_fid(again, b"late\n"),
        EPIPE,
        "a write after stdin closed",
    );
    client.clunk(again).unwrap();
}

/// `stdout` and `stderr` give everything the command wrote there from its start, and a read at
/// the end waits until more arrives, or the command ends.
#[test]
fn stdout_and_stderr_give_everything_and_wait_at_the_end() {
    let noos = alone(&[]);
    let files = tempfile::tempdir().expect("a folder for the signal");
    let go = signal_file(&files, "go");
    let mut client = tree(noos.config());
    let run = started(
        &mut client,
        "run",
        &request(&["out", "first", "err", "oops", "wait", &go, "out", "second"]),
    );
    let path = format!("run/{run}/stdout");

    let fid = client.open(&path, O_RDONLY).unwrap();
    assert_eq!(client.read_at(fid, 0, 4096).unwrap(), b"first\n");

    let waiting = in_background(noos.config(), move |client| {
        let fid = client.open(&path, O_RDONLY).unwrap();
        client.read_at(fid, 6, 4096).unwrap()
    });
    assert!(
        waiting.recv_timeout(STILL_WAITING).is_err(),
        "a read at the end waits for more"
    );
    std::fs::write(&go, "").expect("let the command go on");
    assert_eq!(
        waiting.recv_timeout(ANSWERED_WITHIN).expect("more arrived"),
        b"second\n"
    );

    assert_eq!(read_run(&mut client, "run", run, "status"), "0\n");
    // At the end of a command that ended, a read gives nothing, at once.
    assert_eq!(client.read_at(fid, 13, 4096).unwrap(), b"");
    client.clunk(fid).unwrap();
    assert_eq!(
        read_run(&mut client, "run", run, "stdout"),
        "first\nsecond\n"
    );
    assert_eq!(read_run(&mut client, "run", run, "stderr"), "oops\n");
}

/// A command that writes a lot reads back whole, a small read at a time, each read costing what it
/// returns: 4 MiB in 4 KiB reads, within the time a test allows.
#[test]
fn a_large_output_reads_back_whole_in_small_reads() {
    const SIZE: usize = 4 * 1024 * 1024;
    let noos = alone(&[]);
    let mut client = tree(noos.config());
    let run = started(&mut client, "run", &request(&["bytes", &SIZE.to_string()]));
    assert_eq!(read_run(&mut client, "run", run, "status"), "0\n");
    let path = format!("run/{run}/stdout");
    assert_eq!(client.getattr(&path).unwrap().size, SIZE as u64);

    let began = Instant::now();
    let fid = client.open(&path, O_RDONLY).unwrap();
    let mut read = Vec::with_capacity(SIZE);
    loop {
        let chunk = client.read_at(fid, read.len() as u64, 4096).unwrap();
        if chunk.is_empty() {
            break;
        }
        assert!(chunk.len() <= 4096, "a read gives at most what it asked");
        read.extend_from_slice(&chunk);
        assert_eq!(client.getattr_fid(fid).unwrap().size, SIZE as u64);
    }
    client.clunk(fid).unwrap();

    let expected: Vec<u8> = (0..SIZE)
        .map(|i| u8::try_from(i % 251).expect("a byte"))
        .collect();
    assert!(
        read == expected,
        "read {} bytes, not what was written",
        read.len()
    );
    assert!(
        began.elapsed() < Duration::from_secs(20),
        "reading 4 MiB took {:?}",
        began.elapsed()
    );
}

/// A read of `status` waits until the command ends, then gives the code `noos run` would exit
/// with: the command's own, or 128 + `N` for one ended by signal `N`.
#[test]
fn status_waits_for_the_end_and_gives_the_exit_code() {
    let noos = alone(&[]);
    let files = tempfile::tempdir().expect("a folder for the signal");
    let go = signal_file(&files, "go");
    let mut client = tree(noos.config());
    let run = started(&mut client, "run", &request(&["wait", &go, "exit", "3"]));

    let path = format!("run/{run}/status");
    let waiting = in_background(noos.config(), move |client| {
        client.read_text(&path).unwrap()
    });
    assert!(
        waiting.recv_timeout(STILL_WAITING).is_err(),
        "status waits for the command"
    );
    std::fs::write(&go, "").expect("let the command go on");
    assert_eq!(
        waiting
            .recv_timeout(ANSWERED_WITHIN)
            .expect("the command ended"),
        "3\n"
    );

    let run = started(&mut client, "run", &request(&["signal", "9"]));
    assert_eq!(read_run(&mut client, "run", run, "status"), "137\n");
}

/// A member's command gives its exit code too, and one whose member is lost before it ends gives
/// 255, as `noos run` exits with for its own failures.
#[test]
fn a_member_run_gives_its_exit_code_or_255_when_lost() {
    let pair = Pair::start();
    let dir = format!("nodes/{}/run", pair.there_id);
    let mut client = tree(pair.here.config());

    let run = started(&mut client, &dir, &request(&["err", "bad", "exit", "4"]));
    assert_eq!(read_run(&mut client, &dir, run, "status"), "4\n");
    assert_eq!(read_run(&mut client, &dir, run, "stderr"), "bad\n");

    let run = started(
        &mut client,
        &dir,
        &request(&["out", "ready", "sleep", "60"]),
    );
    let fid = client
        .open(&format!("{dir}/{run}/stdout"), O_RDONLY)
        .unwrap();
    assert_eq!(client.read_at(fid, 0, 4096).unwrap(), b"ready\n");
    client.clunk(fid).unwrap();
    pair.there.stop_node();
    assert_eq!(read_run(&mut client, &dir, run, "status"), "255\n");
}

/// A write to a `run/new` that isn't one line holding a JSON object with a `command` of one or
/// more strings, and in the root's only `cpus` from 1 and `memory` and `gpu_memory` sizes, fails
/// with `EINVAL` and starts nothing. A member's `run/new` takes `command` alone.
#[test]
fn a_request_that_is_not_one_json_line_fails_with_einval() {
    let pair = Pair::start();
    let member = format!("nodes/{}/run", pair.there_id);
    let mut client = tree(pair.here.config());
    let program = test_run_program().to_string_lossy().into_owned();
    let with = |extra: serde_json::Value| {
        let mut object = serde_json::json!({ "command": [program] });
        for (key, value) in extra.as_object().expect("an object") {
            object[key] = value.clone();
        }
        format!("{object}\n")
    };

    let refused_everywhere = [
        String::new(),
        "\n".to_owned(),
        "not json\n".to_owned(),
        format!("[\"{program}\"]\n"),
        "{}\n".to_owned(),
        "{\"command\": []}\n".to_owned(),
        format!("{{\"command\": \"{program}\"}}\n"),
        format!("{{\"command\": [\"{program}\", 1]}}\n"),
        format!("{{\"command\": [\"{program}\"]}}\n{{\"command\": [\"{program}\"]}}\n"),
        format!("{{\"command\":\n[\"{program}\"]}}\n"),
        format!("{{\"command\": [\"{program}\"]}}\n\n"),
        with(serde_json::json!({ "shell": true })),
        with(serde_json::json!({ "cpus": 0 })),
        with(serde_json::json!({ "cpus": 1.5 })),
        with(serde_json::json!({ "cpus": "1" })),
        with(serde_json::json!({ "cpus": -1 })),
        with(serde_json::json!({ "memory": "16" })),
        with(serde_json::json!({ "memory": "16GB" })),
        with(serde_json::json!({ "memory": 16 })),
        with(serde_json::json!({ "gpu_memory": "1.5GiB" })),
        with(serde_json::json!({ "gpu_memory": null })),
    ];
    for line in &refused_everywhere {
        for dir in ["run", &member] {
            assert_errno(
                start(&mut client, dir, line),
                EINVAL,
                &format!("{dir}: {line:?}"),
            );
        }
    }
    for line in [
        with(serde_json::json!({ "cpus": 1 })),
        with(serde_json::json!({ "memory": "1KiB" })),
        with(serde_json::json!({ "gpu_memory": "1KiB" })),
    ] {
        assert_errno(
            start(&mut client, &member, &line),
            EINVAL,
            &format!("{member}: {line:?}"),
        );
    }

    assert_eq!(client.list("run").unwrap(), ["new"]);
    assert_eq!(client.list(&member).unwrap(), ["new"]);
    assert_eq!(pair.there_log(), Vec::<String>::new());
}

/// A second write to the same open of `new`, once it started a run, fails with `EINVAL`, and
/// starts nothing more.
#[test]
fn a_second_request_on_the_same_open_fails_with_einval() {
    let noos = alone(&[]);
    let mut client = tree(noos.config());
    let line = request(&["out", "hi"]);

    let fid = client.open("run/new", O_RDWR).unwrap();
    client.write_fid(fid, line.as_bytes()).unwrap();
    assert_errno(
        client.write_fid(fid, line.as_bytes()),
        EINVAL,
        "a second request",
    );
    assert_eq!(client.read_fid(fid).unwrap(), b"1\n");
    client.clunk(fid).unwrap();
    assert_eq!(client.list("run").unwrap(), ["1", "new"]);
}

/// A run that can't start fails the write and starts nothing: `ENOSPC` when no node has room,
/// `EACCES` when the member doesn't accept `noos run` from this node, and `EIO` when the command
/// can't be started, here or on the member.
#[test]
fn a_run_that_cannot_start_fails_the_write() {
    let mut pair = Pair::joined();
    let member = format!("nodes/{}/run", pair.there_id);
    let mut client = tree(pair.here.config());
    let missing = "/no/such/program";

    for needs in [
        serde_json::json!({ "memory": "1024TiB" }),
        serde_json::json!({ "gpu_memory": "1024TiB" }),
        serde_json::json!({ "cpus": 1_000_000 }),
    ] {
        let mut object = serde_json::json!({ "command": command(&["out", "hi"]) });
        for (key, value) in needs.as_object().expect("an object") {
            object[key] = value.clone();
        }
        assert_errno(
            start(&mut client, "run", &format!("{object}\n")),
            ENOSPC,
            &format!("{needs}"),
        );
    }

    assert_errno(
        start(&mut client, &member, &request(&["out", "hi"])),
        EACCES,
        "not accepted",
    );

    pair.allow();
    let no_program = format!("{}\n", serde_json::json!({ "command": [missing, "arg"] }));
    assert_errno(
        start(&mut client, &member, &no_program),
        EIO,
        "on the member",
    );
    assert_errno(start(&mut client, "run", &no_program), EIO, "on this node");

    assert_eq!(client.list("run").unwrap(), ["new"]);
    assert_eq!(client.list(&member).unwrap(), ["new"]);
}

/// A member that can't be reached fails the write with `EHOSTUNREACH`.
#[test]
fn a_member_that_cannot_be_reached_fails_with_ehostunreach() {
    let stranger: NodeId = STRANGER_HEX.parse().expect("a valid node id");
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    seed_network(&home, &[iroh::EndpointAddr::new(stranger.into())]);
    let node = LocalNode::in_dir_with(&home, |config| {
        config.ping_limit = Duration::from_secs(2);
    });
    let mut client = tree(node.config());
    let dir = format!("nodes/{stranger}/run");

    assert_errno(
        start(&mut client, &dir, &request(&["out", "hi"])),
        EHOSTUNREACH,
        "unreachable",
    );
    assert_eq!(client.list(&dir).unwrap(), ["new"]);
}

/// Closing every handle to a run's files, and the connection, doesn't stop its command.
#[test]
fn closing_every_handle_leaves_the_command_running() {
    let noos = alone(&[]);
    let files = tempfile::tempdir().expect("a folder for the signal");
    let go = signal_file(&files, "go");
    let mut client = tree(noos.config());
    let run = started(
        &mut client,
        "run",
        &request(&["out", "ready", "wait", &go, "out", "done"]),
    );
    let fid = client.open(&format!("run/{run}/stdout"), O_RDONLY).unwrap();
    assert_eq!(client.read_at(fid, 0, 4096).unwrap(), b"ready\n");
    drop(client);

    std::fs::write(&go, "").expect("let the command go on");
    let mut client = tree(noos.config());
    assert_eq!(read_run(&mut client, "run", run, "status"), "0\n");
    assert_eq!(read_run(&mut client, "run", run, "stdout"), "ready\ndone\n");
}

/// A run's directory goes once its command has ended and nothing in it has been open for the time
/// `NOOS_TEST_RUN_KEEP` gives, 60 seconds without it; a file still open keeps it.
#[test]
fn a_run_directory_goes_once_its_command_ended_and_nothing_is_open() {
    let noos = alone(&[(KEEP_VAR, "2")]);
    let mut client = tree(noos.config());
    let run = started(&mut client, "run", &request(&["out", "hi"]));
    let fid = client.open(&format!("run/{run}/stdout"), O_RDONLY).unwrap();
    assert_eq!(read_run(&mut client, "run", run, "status"), "0\n");

    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(client.list("run").unwrap(), [run.to_string(), "new".into()]);
    assert_eq!(client.read_fid(fid).unwrap(), b"hi\n");

    client.clunk(fid).unwrap();
    let closed = Instant::now();
    wait_until("the run's directory to go", || {
        client.list("run").unwrap() == ["new"]
    });
    assert!(
        closed.elapsed() >= Duration::from_millis(1900),
        "gone after {:?}",
        closed.elapsed()
    );
    assert_errno(
        client.walk(&format!("run/{run}")),
        ENOENT,
        "a run that went",
    );
}

/// An invalid `NOOS_TEST_RUN_KEEP` stops the node from starting, and says what it takes.
#[test]
fn an_invalid_keep_is_refused() {
    let output = Noos::new()
        .env(KEEP_VAR, "soon")
        .arg("start")
        .output()
        .expect("run noos start");

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "noos: NOOS_TEST_RUN_KEEP is 'soon'; it takes a whole number of seconds\n"
    );
}

/// Writes to a run's `node`, `stdout`, `stderr` and `status` fail with `EACCES`: opening one to
/// write, writing to one opened to read, and truncating.
#[test]
fn writes_to_a_runs_other_files_fail_with_eacces() {
    let noos = alone(&[]);
    let mut client = tree(noos.config());
    let run = started(&mut client, "run", &request(&["out", "hi"]));
    assert_eq!(read_run(&mut client, "run", run, "status"), "0\n");

    for file in ["node", "stdout", "stderr", "status"] {
        let path = format!("run/{run}/{file}");
        for flags in [O_WRONLY, O_RDWR, O_RDONLY | O_TRUNC] {
            assert_errno(
                client.open(&path, flags),
                EACCES,
                &format!("open {path} with {flags:o}"),
            );
        }
        let fid = client.open(&path, O_RDONLY).unwrap();
        assert_errno(
            client.write_fid(fid, b"changed\n"),
            EACCES,
            &format!("write {path}"),
        );
        client.clunk(fid).unwrap();
        assert_errno(
            client.truncate(&path, 0),
            EACCES,
            &format!("truncate {path}"),
        );
    }
    assert_eq!(read_run(&mut client, "run", run, "stdout"), "hi\n");
    assert_eq!(
        read_run(&mut client, "run", run, "node"),
        format!("{}\n", node_id(noos.config()))
    );
}

/// Nodes on machines the tests make, whose free memory is known.
#[cfg(target_os = "linux")]
mod machines {
    use super::{command, read_run, started, tree};
    use crate::{
        common::{Inviter, Noos, node_id},
        resources::{MEMBER_WITHIN, Machine, until_shown},
    };

    /// A [`Machine::full`] with `kib` KiB of memory available, as `/proc/meminfo` says.
    fn machine(model: &str, kib: u64) -> Machine {
        let machine = Machine::full(model);
        machine.file(
            "/proc/meminfo",
            &format!("MemTotal:       99999999 kB\nMemAvailable:   {kib} kB\n"),
        );
        machine
    }

    /// A run from the root's `run/new` runs where `noos run` with the same requirements would:
    /// this node when it has room, and otherwise the member that has, in the home folder of the
    /// user that member's node runs as.
    #[test]
    fn a_run_from_the_root_runs_where_noos_run_would_choose() {
        let machines = [
            machine("Here CPU", 20_447_232),
            machine("Most CPU", 41_943_040),
        ];
        let most = Inviter::spawn_with(|config| machines[1].host_config(config));
        let here_dir = tempfile::tempdir().expect("here's NOOS_HOME");
        let mut here = Noos::in_dir(&here_dir);
        machines[0]
            .host(here.args(["join", &most.invite().to_string()]))
            .assert()
            .success();
        until_shown(&mut here, MEMBER_WITHIN, "every node's usage", |shown| {
            shown.contains("\n  free    19.5 GiB\n") && shown.contains("\n  free    40.0 GiB\n")
        });
        let here_id = node_id(here.config());
        most.node().accept_runs(here_id);
        let mut client = tree(here.config());
        let line = |memory: &str| {
            format!(
                "{}\n",
                serde_json::json!({ "command": command(&["cwd"]), "memory": memory })
            )
        };

        // 19.5 GiB is 19968 MiB, to the byte.
        let run = started(&mut client, "run", &line("19968MiB"));
        assert_eq!(
            read_run(&mut client, "run", run, "node"),
            format!("{here_id}\n")
        );

        let run = started(&mut client, "run", &line("19969MiB"));
        assert_eq!(
            read_run(&mut client, "run", run, "node"),
            format!("{}\n", most.id())
        );
        assert_eq!(read_run(&mut client, "run", run, "status"), "0\n");
        let cwd = read_run(&mut client, "run", run, "stdout");
        let home = std::env::home_dir().expect("the home folder of this test's user");
        assert!(
            super::same_dir(std::path::Path::new(cwd.trim_end()), &home),
            "ran in {cwd}"
        );
    }
}
