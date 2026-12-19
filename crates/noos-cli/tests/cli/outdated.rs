//! A node that still runs an older noos, from before `noos resources`: one that says, in its
//! hello, that it speaks local protocol 5 or below, and so could not read the request.
//!
//! `noos resources` tells the person to restart it rather than sending a request it cannot
//! read. The node here is a stand-in: a Unix socket at the node's socket path that answers
//! `Hello` the way a node on that protocol does, and records every request it is sent.

use std::{
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

use crate::common::{Noos, STRANGER_HEX};

/// The variant index of `Hello` in the local protocol's requests and replies: the first of
/// each, spelled out here because the order of the variants is part of the encoding.
const HELLO: u8 = 0;

/// The variant index of `Resources` in the local protocol's requests.
const RESOURCES_REQUEST: u8 = 7;

/// The variant index of `Resources` in the local protocol's replies.
const RESOURCES_REPLY: u8 = 8;

/// A stand-in node on `run`'s socket path that answers `Hello` as a node on `protocol`
/// does, and keeps the body of every request it is sent.
struct OldNode {
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl OldNode {
    fn serve(run: &Noos, protocol: u8) -> OldNode {
        OldNode::serve_with(run, protocol, None)
    }

    /// The same, answering a `Resources` request with `resources`, the body of its reply.
    fn serve_with(run: &Noos, protocol: u8, resources: Option<Vec<u8>>) -> OldNode {
        let config = run.config();
        config.create_data_dir().expect("create the data directory");
        let listener = UnixListener::bind(&config.socket_path).expect("bind the node's socket");
        listener
            .set_nonblocking(true)
            .expect("a non-blocking listener");

        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (requests, stop) = (Arc::clone(&requests), Arc::clone(&stop));
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            answer(stream, protocol, resources.as_deref(), &requests);
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(10)),
                    }
                }
            })
        };

        OldNode {
            requests,
            stop,
            thread: Some(thread),
        }
    }

    /// Every request body it was sent, in order.
    fn requests(&self) -> Vec<Vec<u8>> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl Drop for OldNode {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Answer one connection: `Hello` with this node's ID and `protocol`, `Resources` with
/// `resources` when there is one, and nothing else, until the client hangs up.
fn answer(
    mut stream: UnixStream,
    protocol: u8,
    resources: Option<&[u8]>,
    requests: &Mutex<Vec<Vec<u8>>>,
) {
    stream.set_nonblocking(false).expect("a blocking stream");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("a read timeout");
    loop {
        let mut len = [0u8; 4];
        if stream.read_exact(&mut len).is_err() {
            return;
        }
        let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
        if stream.read_exact(&mut body).is_err() {
            return;
        }
        requests.lock().expect("requests lock").push(body.clone());
        let reply = match (body.as_slice(), resources) {
            // `Reply::Hello { node, protocol }`: the variant, the 32 bytes of the ID, then the
            // protocol as a varint, which is one byte below 128.
            ([HELLO], _) => {
                let mut reply = vec![HELLO];
                reply.extend(hex(STRANGER_HEX));
                reply.push(protocol);
                reply
            }
            ([RESOURCES_REQUEST], Some(resources)) => resources.to_vec(),
            // A node on this protocol cannot read anything newer: it hangs up.
            _ => return,
        };
        let mut frame = u32::try_from(reply.len())
            .expect("a length that fits")
            .to_be_bytes()
            .to_vec();
        frame.extend(reply);
        if stream.write_all(&frame).is_err() {
            return;
        }
    }
}

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
        .collect()
}

/// Against a node on protocol 5, `noos resources` asks it nothing past the hello: exit 1,
/// nothing on stdout, and one line on stderr that says to restart the node.
#[test]
fn resources_against_a_node_on_an_older_noos_says_to_restart_it() {
    let mut run = Noos::new();
    let node = OldNode::serve(&run, 5);

    run.arg("resources").assert().code(1).stdout("").stderr(
        "noos: the node runs an older version of noos (protocol 5); restart it with noos \
             stop and noos start\n",
    );

    assert_eq!(
        node.requests(),
        [vec![HELLO]],
        "only the hello was sent, and no Resources request",
    );
}

/// The same stand-in on protocol 6, the first that answers `Resources`, is sent the request:
/// so 5 is where the line is drawn, not somewhere lower.
#[test]
fn resources_against_a_node_on_protocol_6_sends_the_request() {
    let mut run = Noos::new();
    let node = OldNode::serve(&run, 6);

    // The stand-in hangs up on the request, so the command fails, for another reason.
    let output = run.arg("resources").output().expect("run the noos binary");
    let err = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(1), "{err}");
    assert!(!err.contains("older version"), "{err}");
    let requests = node.requests();
    assert_eq!(requests.len(), 2, "the hello and the request: {requests:?}");
    assert_eq!(requests[0], [HELLO]);
    assert_ne!(requests[1], [HELLO], "the second is the Resources request");
}

/// Against a node on protocol 7, from before nodes measured their usage, `noos resources`
/// asks for its resources and nothing more, and shows its busy and free as unknown.
#[test]
fn resources_against_a_node_on_protocol_7_shows_busy_and_free_unknown() {
    let mut run = Noos::new();
    // `Reply::Resources`: a Linux machine that knows nothing else, and no members.
    let mut reply = vec![RESOURCES_REPLY, 5];
    reply.extend(b"linux");
    reply.extend([0, 0, 0, 0, 0, 0]);
    let node = OldNode::serve_with(&run, 7, Some(reply));

    run.arg("resources")
        .assert()
        .success()
        .stderr("")
        .stdout(format!(
            "{STRANGER_HEX} (self)\n  system  linux unknown\n  cpu     unknown\n  busy    unknown\n\
         \x20 memory  unknown\n  free    unknown\n"
        ));

    assert_eq!(
        node.requests(),
        [vec![HELLO], vec![RESOURCES_REQUEST]],
        "only the hello and the Resources request were sent",
    );
}
