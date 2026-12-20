use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(10);

pub(crate) trait Accepting: Send + 'static {
    type Stream: Read + Write + Send + 'static;

    fn nonblocking(&self);

    fn take(&self) -> std::io::Result<Self::Stream>;

    fn twin(stream: &Self::Stream) -> Self::Stream;

    fn read_within(stream: &Self::Stream, wait: Duration);
}

impl Accepting for TcpListener {
    type Stream = TcpStream;

    fn nonblocking(&self) {
        self.set_nonblocking(true)
            .expect("a listener that can be stopped");
    }

    fn take(&self) -> std::io::Result<TcpStream> {
        let (stream, _) = self.accept()?;
        stream.set_nonblocking(false).expect("a blocking stream");
        Ok(stream)
    }

    fn twin(stream: &TcpStream) -> TcpStream {
        stream.try_clone().expect("clone the stream")
    }

    fn read_within(stream: &TcpStream, wait: Duration) {
        stream.set_read_timeout(Some(wait)).expect("a read timeout");
    }
}

#[cfg(unix)]
impl Accepting for std::os::unix::net::UnixListener {
    type Stream = std::os::unix::net::UnixStream;

    fn nonblocking(&self) {
        self.set_nonblocking(true)
            .expect("a listener that can be stopped");
    }

    fn take(&self) -> std::io::Result<Self::Stream> {
        let (stream, _) = self.accept()?;
        stream.set_nonblocking(false).expect("a blocking stream");
        Ok(stream)
    }

    fn twin(stream: &Self::Stream) -> Self::Stream {
        stream.try_clone().expect("clone the stream")
    }

    fn read_within(stream: &Self::Stream, wait: Duration) {
        let _ = stream.set_read_timeout(Some(wait));
    }
}

pub(crate) struct Background {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Background {
    pub(crate) fn spawn(work: impl FnOnce(Arc<AtomicBool>) + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let thread = thread::spawn(move || work(stopping));
        Self {
            stop,
            thread: Some(thread),
        }
    }

    pub(crate) fn stopped(stop: &AtomicBool) -> bool {
        stop.load(Ordering::SeqCst)
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(crate) struct Serving {
    _background: Background,
}

impl Serving {
    pub(crate) fn start<L: Accepting>(
        listener: L,
        mut handle: impl FnMut(L::Stream) -> bool + Send + 'static,
    ) -> Self {
        listener.nonblocking();
        let background = Background::spawn(move |stop| {
            while !Background::stopped(&stop) {
                match listener.take() {
                    Ok(stream) => {
                        if !handle(stream) {
                            break;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            _background: background,
        }
    }

    pub(crate) fn labelled(addr: SocketAddr, label: &'static str) -> Self {
        Self::start(bind_tcp(addr), move |stream| {
            thread::spawn(move || {
                let mut writer = TcpListener::twin(&stream);
                let mut reader = stream;
                if writer.write_all(format!("{label}\n").as_bytes()).is_ok() {
                    let _ = std::io::copy(&mut reader, &mut writer);
                }
            });
            true
        })
    }
}

pub(crate) struct Accepted<L: Accepting> {
    accepted: mpsc::Receiver<L::Stream>,
    _serving: Serving,
}

impl<L: Accepting> Accepted<L> {
    pub(crate) fn serve(listener: L, echo: bool) -> Self {
        let (tx, accepted) = mpsc::channel();
        let serving = Serving::start(listener, move |stream| {
            if echo {
                thread::spawn(move || {
                    let mut reader = L::twin(&stream);
                    let mut writer = stream;
                    let _ = std::io::copy(&mut reader, &mut writer);
                });
                true
            } else {
                tx.send(stream).is_ok()
            }
        });
        Self {
            accepted,
            _serving: serving,
        }
    }

    pub(crate) fn next(&self, what: &str) -> L::Stream {
        let stream = self
            .accepted
            .recv_timeout(WAIT)
            .unwrap_or_else(|_| panic!("a connection to the exposed {what}"));
        L::read_within(&stream, WAIT);
        stream
    }
}

pub(crate) fn bind_tcp(addr: SocketAddr) -> TcpListener {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match TcpListener::bind(addr) {
            Ok(listener) => return listener,
            Err(err)
                if err.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => panic!("bind {addr}: {err}"),
        }
    }
}

pub(crate) fn label(stream: &mut TcpStream) -> String {
    let mut line = Vec::new();
    let mut byte = [0];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => panic!("the connection closed before a label: {line:?}"),
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => line.push(byte[0]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => (),
            Err(err) => panic!("no label within {WAIT:?}: {err}"),
        }
    }
    String::from_utf8(line).expect("a UTF-8 label")
}
