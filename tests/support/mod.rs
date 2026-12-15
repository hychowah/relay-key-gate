//! Shared test helpers: temporary folders and the test upstream, a plain
//! HTTP server on loopback that records each request and answers it.
#![allow(dead_code)]

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// A folder of its own for one test, removed when dropped.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> TempDir {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::SeqCst);
        let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{name}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Where this test's store goes.
    pub fn store(&self) -> PathBuf {
        self.0.join("store.json")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One request as the test upstream received it.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Every byte received: head and body.
    pub raw: Vec<u8>,
}

impl Recorded {
    /// Every value of the named header.
    pub fn header(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

/// A plain HTTP server on `127.0.0.1:0` that stands in for a service.
pub struct TestUpstream {
    pub addr: SocketAddr,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl TestUpstream {
    /// Answers every request with `answer`, byte for byte, then closes.
    pub fn answering(answer: &[u8]) -> TestUpstream {
        let answer = answer.to_vec();
        TestUpstream::start(move |mut stream| {
            stream.write_all(&answer).unwrap();
        })
    }

    /// Answers one request with `head`, then writes each chunk sent on the
    /// returned channel as it arrives, and closes when the sender is dropped.
    pub fn streaming(head: &[u8]) -> (TestUpstream, Sender<Vec<u8>>) {
        let head = head.to_vec();
        let (sender, receiver) = channel::<Vec<u8>>();
        let receiver = Mutex::new(Some(receiver));
        let upstream = TestUpstream::start(move |mut stream| {
            let receiver: Receiver<Vec<u8>> = receiver
                .lock()
                .unwrap()
                .take()
                .expect("one streamed request");
            stream.write_all(&head).unwrap();
            for chunk in receiver {
                stream.write_all(&chunk).unwrap();
            }
        });
        (upstream, sender)
    }

    /// Answers one request with `answer` (empty for no answer at all), then
    /// stays silent, and reports on the returned channel when key-gate closes
    /// the connection: a read returns 0 or fails. Gives up after 10 s.
    pub fn silent(answer: &[u8]) -> (TestUpstream, Receiver<()>) {
        let answer = answer.to_vec();
        let (sender, receiver) = channel::<()>();
        let sender = Mutex::new(sender);
        let upstream = TestUpstream::start(move |mut stream| {
            stream.write_all(&answer).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut chunk = [0u8; 1024];
            let closed = loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break true,
                    Ok(_) => {}
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                        break false;
                    }
                    Err(_) => break true,
                }
            };
            if closed {
                let _ = sender.lock().unwrap().send(());
            }
        });
        (upstream, receiver)
    }

    fn start(reply: impl Fn(TcpStream) + Send + Sync + 'static) -> TestUpstream {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let reply = Arc::new(reply);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let recorded = Arc::clone(&recorded);
                let reply = Arc::clone(&reply);
                thread::spawn(move || {
                    if let Some(request) = read_request(&mut stream) {
                        recorded.lock().unwrap().push(request);
                        reply(stream);
                    }
                });
            }
        });
        TestUpstream { addr, requests }
    }

    /// The origin to give key-gate for this upstream.
    pub fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The requests received so far.
    pub fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Recorded> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&chunk[..n]);
        let mut headers = [httparse::EMPTY_HEADER; 128];
        let mut request = httparse::Request::new(&mut headers);
        if let httparse::Status::Complete(length) = request.parse(&raw).ok()? {
            let headers: Vec<(String, String)> = request
                .headers
                .iter()
                .map(|h| {
                    (
                        h.name.to_string(),
                        String::from_utf8_lossy(h.value).into_owned(),
                    )
                })
                .collect();
            let body_length: usize = headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
                .map_or(0, |(_, v)| v.parse().unwrap());
            let method = request.method.unwrap().to_string();
            let target = request.path.unwrap().to_string();
            while raw.len() < length + body_length {
                let n = stream.read(&mut chunk).ok()?;
                if n == 0 {
                    return None;
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            let body = raw[length..length + body_length].to_vec();
            return Some(Recorded {
                method,
                target,
                headers,
                body,
                raw,
            });
        }
    }
}
