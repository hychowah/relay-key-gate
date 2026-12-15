//! The gateway: the service that apps send their requests to.
//!
//! It runs as key-gate's own Linux user, listening on [`crate::ADDRESS`]
//! only, under the firewall rule in `deploy/firewall.nft`, which lets that
//! user send only over loopback and NordVPN's interface. It is the only code
//! in key-gate that opens network connections.
//!
//! # What apps see
//!
//! An app sends a normal HTTP/1.1 request for its service, with its pass
//! where the service's key goes (see `services`). One request per
//! connection; the connection closes after the answer.
//!
//! - **Request:** any method and path; key-gate answers `/key-gate/status`
//!   itself (below). Method, target and headers go to the service unchanged,
//!   except: the credential place gets the real key; `Host` is the service's;
//!   the hop-by-hop headers (`Connection`, `Keep-Alive`, `Proxy-Connection`,
//!   `Proxy-Authorization`, `TE`, `Trailer`, `Upgrade`, `Transfer-Encoding`)
//!   are dropped; `Connection: close` is added.
//! - **Request body:** needs `Content-Length`; a request without it has no
//!   body. The body goes to the service only after every check passed.
//! - **Answer:** the status line and headers as the service sent them, except
//!   that `Connection` and `Keep-Alive` become `Connection: close`. The body
//!   bytes are relayed as they arrive, with the service's own framing
//!   (chunked or not), until the service closes; then the app's connection
//!   closes. Nothing is decompressed or buffered, so streams stay streams.
//!   An interim answer (1xx, such as `100 Continue`) goes to the app as it
//!   came, before the final one.
//! - **Limits:** the head is at most 64 KiB and 100 headers, read within
//!   30 s. The service is resolved by the system resolver, with 10 s to
//!   connect to each address and TLS 1.3 for `https` origins; a read or write
//!   that waits 600 s fails. A failure mid-stream closes both connections.
//! - **App gone:** when the app closes its connection while key-gate waits on
//!   or relays the service's answer, key-gate drops its request to the
//!   service at once and writes nothing more to the app. An app that closes
//!   only its sending side counts as gone, as with nginx's default. Bytes the
//!   app sends after its request are discarded.
//!
//! # Checks and refusals
//!
//! In this order, before anything is sent:
//!
//! 1. The head is readable and within the limits, and a body has
//!    `Content-Length`. Otherwise 400.
//! 2. Exactly one credential place holds a value (more than one is 400), and
//!    that value is the pass of an app whose service takes its key in that
//!    place. The pass names the service. Otherwise 401.
//! 3. For `/key-gate/status`, key-gate's own answer (below), and nothing
//!    more.
//! 4. The store holds that service's key. Otherwise 503.
//! 5. NordVPN is connected (an answer at most 1 s old). Otherwise 503.
//!
//! If the service cannot be reached before it answers, the answer is 502;
//! anything else that fails is 500. Refusals are plain text that names the
//! problem, so an app that prints its library's error shows why. All but the
//! 401 and the 502 carry `x-should-retry: false`, which stops the Anthropic
//! and OpenAI libraries retrying what a retry cannot fix.
//!
//! # key-gate's own answer
//!
//! When the path, without its query, is `/key-gate/status`, key-gate answers
//! the request itself once check 2 has passed, whatever the method:
//! `200` with `Content-Type: application/json` and
//! `{"service":"<name>","key_set":<bool>}`, where `<name>` is the pass's
//! service and `key_set` says whether the store holds its key. Nothing goes
//! to the service and NordVPN is not checked, so an app can ask at any time;
//! a wrong pass gets the usual 401. No service uses this path, so it is never
//! forwarded. The answer is written like a refusal and logged like any other
//! request.
//!
//! # Keys and passes stay out of logs
//!
//! `log_line` builds every request's log line: app, service, method, path
//! without its query, status, bytes relayed, seconds and a fixed label for
//! what went wrong. It goes to the injected writer (stderr, so the journal
//! when installed). Error labels are fixed text, never a wrapped error's text.
//! Types that hold a key or a pass have no `Debug`. [`serve`] installs a
//! panic hook that prints only the panic's location.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::ADDRESS;
use crate::nordvpn::{self, Vpn};
use crate::services::{Credential, Service, services};
use crate::store;

const HEAD_LIMIT: usize = 64 * 1024;
const HEADER_LIMIT: usize = 100;
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(600);
/// How long a refused connection is drained, so the app reads the refusal
/// before the connection closes.
const LINGER: Duration = Duration::from_secs(2);
const HOP_BY_HOP: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authorization",
    "te",
    "trailer",
    "upgrade",
    "transfer-encoding",
];
const NOT_SENT: &str = "No API request was sent.";
/// The path key-gate answers itself.
const STATUS_PATH: &str = "/key-gate/status";

/// What the gateway needs, so tests can run it with a temporary store, a
/// test upstream and a fixed NordVPN answer.
pub struct Settings {
    /// Where to listen, such as `127.0.0.1:3280`.
    pub address: String,
    /// The store file, read on every request.
    pub store_path: PathBuf,
    /// The services, each with its origin and credential place.
    pub services: Vec<Service>,
    /// The NordVPN check.
    pub vpn: fn() -> Vpn,
    /// Where log lines go.
    pub log: Box<dyn Write + Send>,
}

impl Settings {
    /// The installed service's settings.
    pub fn production() -> Settings {
        Settings {
            address: ADDRESS.to_string(),
            store_path: PathBuf::from(store::PATH),
            services: services(),
            vpn: nordvpn::check,
            log: Box::new(io::stderr()),
        }
    }
}

/// A bound gateway, ready to run.
pub struct Gateway {
    listener: TcpListener,
    shared: Arc<Shared>,
}

struct Shared {
    store_path: PathBuf,
    upstreams: Vec<Upstream>,
    /// The distinct places the services take their keys in, where a pass is
    /// looked for.
    places: Vec<Credential>,
    vpn: fn() -> Vpn,
    log: Mutex<Box<dyn Write + Send>>,
    tls: Arc<ClientConfig>,
}

/// A service with its origin taken apart.
struct Upstream {
    service: Service,
    host: String,
    port: u16,
    /// `host[:port]` as the origin writes it, for the `Host` header.
    authority: String,
    /// The TLS name for `https` origins; `None` for `http`.
    tls_name: Option<ServerName<'static>>,
}

impl Upstream {
    fn new(service: Service) -> io::Result<Upstream> {
        let invalid = || {
            io::Error::new(
                ErrorKind::InvalidInput,
                "a service origin is not scheme://host[:port]",
            )
        };
        let (tls, authority) = if let Some(rest) = service.origin.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = service.origin.strip_prefix("http://") {
            (false, rest)
        } else {
            return Err(invalid());
        };
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().map_err(|_| invalid())?),
            None => (authority, if tls { 443 } else { 80 }),
        };
        if host.is_empty() || host.contains(['/', '?', '#', '@']) {
            return Err(invalid());
        }
        let tls_name = match tls {
            true => Some(ServerName::try_from(host.to_string()).map_err(|_| invalid())?),
            false => None,
        };
        Ok(Upstream {
            host: host.to_string(),
            port,
            authority: authority.to_string(),
            tls_name,
            service,
        })
    }
}

/// Checks the settings and binds the listening address.
pub fn bind(settings: Settings) -> io::Result<Gateway> {
    let upstreams = settings
        .services
        .into_iter()
        .map(Upstream::new)
        .collect::<io::Result<Vec<_>>>()?;
    let mut places = Vec::new();
    for upstream in &upstreams {
        if !places.contains(&upstream.service.credential) {
            places.push(upstream.service.credential);
        }
    }
    let roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.into(),
    };
    // rustls 0.23.48 deprecates its ring provider because ring has no
    // post-quantum key exchange; ring is the chosen provider (aws-lc-rs needs
    // a larger C build), so TLS 1.3 uses classical key exchange.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let tls = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| io::Error::other("TLS 1.3 is not available"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let listener = TcpListener::bind(&settings.address)?;
    let shared = Shared {
        store_path: settings.store_path,
        upstreams,
        places,
        vpn: settings.vpn,
        log: Mutex::new(settings.log),
        tls: Arc::new(tls),
    };
    Ok(Gateway {
        listener,
        shared: Arc::new(shared),
    })
}

impl Gateway {
    /// The address the gateway listens on.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves connections, each on its own thread, forever.
    pub fn run(self) -> ! {
        loop {
            match self.listener.accept() {
                Ok((client, _)) => {
                    let shared = Arc::clone(&self.shared);
                    let spawned = thread::Builder::new().spawn(move || handle(&shared, client));
                    if spawned.is_err() {
                        self.shared
                            .log(&Entry::failed("thread not started"), Duration::ZERO);
                    }
                }
                Err(_) => {
                    self.shared
                        .log(&Entry::failed("accept failed"), Duration::ZERO);
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

/// Runs the installed gateway: the whole of `key-gate-serve`.
pub fn serve() -> ExitCode {
    std::panic::set_hook(Box::new(|info| match info.location() {
        Some(place) => eprintln!(
            "key-gate: internal error at {}:{}",
            place.file(),
            place.line()
        ),
        None => eprintln!("key-gate: internal error"),
    }));
    match bind(Settings::production()) {
        Ok(gateway) => gateway.run(),
        Err(error) => {
            eprintln!("key-gate: cannot listen on {ADDRESS} ({})", error.kind());
            ExitCode::FAILURE
        }
    }
}

/// What one connection did, for its log line. It never holds a key, a pass
/// or a query string.
#[derive(Default)]
struct Entry {
    app: Option<String>,
    service: Option<&'static str>,
    method: Option<String>,
    path: Option<String>,
    status: Option<u16>,
    bytes: u64,
    kind: Option<&'static str>,
}

impl Entry {
    fn failed(kind: &'static str) -> Entry {
        Entry {
            kind: Some(kind),
            ..Entry::default()
        }
    }
}

/// Builds a log line. Every line the gateway logs comes from here.
fn log_line(entry: &Entry, elapsed: Duration) -> String {
    let dash = |value: Option<&str>| value.unwrap_or("-").to_string();
    let status = entry.status.map_or("-".to_string(), |s| s.to_string());
    let mut line = format!(
        "{} {} {} {} {} {} {:.3}s",
        dash(entry.app.as_deref()),
        dash(entry.service),
        dash(entry.method.as_deref()),
        dash(entry.path.as_deref()),
        status,
        entry.bytes,
        elapsed.as_secs_f64()
    );
    if let Some(kind) = entry.kind {
        line.push(' ');
        line.push_str(kind);
    }
    line
}

impl Shared {
    fn log(&self, entry: &Entry, elapsed: Duration) {
        let line = log_line(entry, elapsed);
        let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writeln!(log, "{line}");
        let _ = log.flush();
    }
}

/// An app's request head. It holds the pass, so it has no `Debug`.
struct Request {
    method: String,
    target: String,
    headers: Vec<(String, Vec<u8>)>,
    /// Bytes read after the head: the start of the body.
    rest: Vec<u8>,
}

/// Why a connection ended without relaying the service's whole answer.
enum Stop {
    /// Answer with key-gate's own reply: a refusal or the status answer.
    Reply(Reply),
    /// Close without an answer: the app left, or the answer already started.
    Close(&'static str),
}

/// An answer key-gate writes itself, in place of the service's.
struct Reply {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    body: String,
    no_retry: bool,
    /// The log's label for what went wrong; none for the status answer.
    kind: Option<&'static str>,
}

fn refuse(
    status: u16,
    reason: &'static str,
    text: String,
    no_retry: bool,
    kind: &'static str,
) -> Stop {
    Stop::Reply(Reply {
        status,
        reason,
        content_type: "text/plain; charset=utf-8",
        body: text,
        no_retry,
        kind: Some(kind),
    })
}

/// key-gate's own answer to [`STATUS_PATH`]: whether the store holds the
/// key of the pass's service.
fn status_answer(service: &str, key_set: bool) -> Stop {
    Stop::Reply(Reply {
        status: 200,
        reason: "OK",
        content_type: "application/json",
        body: format!(r#"{{"service":"{service}","key_set":{key_set}}}"#),
        no_retry: false,
        kind: None,
    })
}

fn unreadable(kind: &'static str) -> Stop {
    let text = format!("key-gate could not read this request ({kind}). {NOT_SENT}");
    refuse(400, "Bad Request", text, true, kind)
}

fn unknown_pass() -> Stop {
    let text =
        format!("key-gate does not know this pass: it is wrong or was cancelled. {NOT_SENT}");
    refuse(401, "Unauthorized", text, false, "unknown pass")
}

fn no_key(service: &str) -> Stop {
    let text = format!(
        "key-gate holds no {service} key yet; set it with: sudo key-gate set-key {service}. {NOT_SENT}"
    );
    refuse(503, "Service Unavailable", text, true, "no key")
}

fn vpn_down(reason: &'static str) -> Stop {
    let text = format!(
        "NordVPN is not connected, so key-gate refused the request. Connect NordVPN and try again. {NOT_SENT}"
    );
    refuse(503, "Service Unavailable", text, true, reason)
}

fn unreachable(host: &str, kind: &'static str) -> Stop {
    let text = format!("key-gate could not reach {host} ({kind}).");
    refuse(502, "Bad Gateway", text, false, kind)
}

fn failed(kind: &'static str) -> Stop {
    let text = format!("key-gate failed ({kind}); see journalctl -u key-gate.");
    refuse(500, "Internal Server Error", text, true, kind)
}

fn handle(shared: &Shared, mut client: TcpStream) {
    let started = Instant::now();
    let mut entry = Entry::default();
    let _ = client.set_write_timeout(Some(IDLE_TIMEOUT));
    match exchange(shared, &mut client, &mut entry) {
        Ok(()) => {
            let _ = client.shutdown(Shutdown::Write);
        }
        Err(Stop::Close(kind)) => entry.kind = Some(kind),
        Err(Stop::Reply(reply)) => {
            entry.status = Some(reply.status);
            entry.kind = reply.kind;
            answer(&mut client, &reply);
        }
    }
    shared.log(&entry, started.elapsed());
}

/// Checks one request, sends it and relays the answer.
fn exchange(shared: &Shared, client: &mut TcpStream, entry: &mut Entry) -> Result<(), Stop> {
    let request = read_request(client)?;
    entry.method = Some(request.method.clone());
    let path = request.target.split('?').next().unwrap_or_default();
    entry.path = Some(path.to_string());
    let body_length = content_length(&request.headers)?;

    let mut found = shared.places.iter().filter_map(|place| {
        let pass = place.find(&request.target, &request.headers)?;
        Some((*place, pass))
    });
    let (place, pass) = found.next().ok_or_else(unknown_pass)?;
    if found.next().is_some() {
        return Err(unreadable("credentials in more than one place"));
    }
    let store = store::read(&shared.store_path).map_err(|_| failed("store unreadable"))?;
    let (app, service) = store.app_for(pass).ok_or_else(unknown_pass)?;
    let upstream = shared
        .upstreams
        .iter()
        .find(|u| u.service.name == service && u.service.credential == place)
        .ok_or_else(unknown_pass)?;
    let name = upstream.service.name;
    entry.app = Some(app.to_string());
    entry.service = Some(name);
    if path == STATUS_PATH {
        return Err(status_answer(name, store.key(name).is_some()));
    }
    let key = store.key(name).ok_or_else(|| no_key(name))?;
    if let Vpn::Down(reason) = (shared.vpn)() {
        return Err(vpn_down(reason));
    }

    let Request {
        method,
        target,
        headers,
        rest,
    } = request;
    let (target, headers) = upstream.service.credential.replace(target, headers, key);
    let head = upstream_head(upstream, &method, &target, &headers);
    let mut conn = connect(shared, upstream)?;
    send(&mut conn, client, upstream, &head, &rest, body_length)?;
    let watch = Watch::start(client, &conn);
    let relayed = relay(&mut conn, client, upstream, entry);
    if watch.is_some_and(Watch::finish) {
        return Err(Stop::Close("app closed"));
    }
    relayed
}

fn read_request(client: &mut TcpStream) -> Result<Request, Stop> {
    let deadline = Instant::now() + HEAD_TIMEOUT;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(unreadable("timed out"));
        }
        let _ = client.set_read_timeout(Some(left));
        match client.read(&mut chunk) {
            Ok(0) => return Err(Stop::Close("app closed")),
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if is_timeout(&e) => return Err(unreadable("timed out")),
            Err(_) => return Err(Stop::Close("app closed")),
        }
        let mut headers = [httparse::EMPTY_HEADER; HEADER_LIMIT];
        let mut parsed = httparse::Request::new(&mut headers);
        match parsed.parse(&buffer) {
            Ok(httparse::Status::Complete(length)) if length <= HEAD_LIMIT => {
                return Ok(Request {
                    method: parsed.method.unwrap_or_default().to_string(),
                    target: parsed.path.unwrap_or_default().to_string(),
                    headers: parsed
                        .headers
                        .iter()
                        .map(|h| (h.name.to_string(), h.value.to_vec()))
                        .collect(),
                    rest: buffer[length..].to_vec(),
                });
            }
            Ok(httparse::Status::Partial) if buffer.len() < HEAD_LIMIT => {}
            Ok(_) => return Err(unreadable("head too large")),
            Err(httparse::Error::TooManyHeaders) => return Err(unreadable("too many headers")),
            Err(_) => return Err(unreadable("malformed head")),
        }
    }
}

fn content_length(headers: &[(String, Vec<u8>)]) -> Result<u64, Stop> {
    if headers
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("transfer-encoding"))
    {
        return Err(unreadable("body without Content-Length"));
    }
    let mut length = None;
    for (_, value) in headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("content-length"))
    {
        let parsed = std::str::from_utf8(value)
            .ok()
            .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|v| v.parse::<u64>().ok());
        match (parsed, length) {
            (Some(new), None) => length = Some(new),
            (Some(new), Some(old)) if new == old => {}
            _ => return Err(unreadable("bad Content-Length")),
        }
    }
    Ok(length.unwrap_or(0))
}

fn upstream_head(
    upstream: &Upstream,
    method: &str,
    target: &str,
    headers: &[(String, Vec<u8>)],
) -> Vec<u8> {
    let mut head = format!(
        "{method} {target} HTTP/1.1\r\nHost: {}\r\n",
        upstream.authority
    )
    .into_bytes();
    for (name, value) in headers {
        let dropped = name.eq_ignore_ascii_case("host")
            || HOP_BY_HOP.iter().any(|h| name.eq_ignore_ascii_case(h));
        if !dropped {
            head.extend_from_slice(name.as_bytes());
            head.extend_from_slice(b": ");
            head.extend_from_slice(value);
            head.extend_from_slice(b"\r\n");
        }
    }
    head.extend_from_slice(b"Connection: close\r\n\r\n");
    head
}

/// A connection to a service: plain for the test upstream, TLS otherwise.
enum Conn {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.read(buf),
            Conn::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.write(buf),
            Conn::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Conn::Plain(s) => s.flush(),
            Conn::Tls(s) => s.flush(),
        }
    }
}

impl Conn {
    /// The TCP socket under the connection, TLS or not.
    fn socket(&self) -> &TcpStream {
        match self {
            Conn::Plain(s) => s,
            Conn::Tls(s) => &s.sock,
        }
    }
}

fn connect(shared: &Shared, upstream: &Upstream) -> Result<Conn, Stop> {
    let host = upstream.host.as_str();
    let addresses = (host, upstream.port)
        .to_socket_addrs()
        .map_err(|_| unreachable(host, "name not resolved"))?;
    let mut kind = "name not resolved";
    let mut socket = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(s) => {
                socket = Some(s);
                break;
            }
            Err(e) if is_timeout(&e) => kind = "timed out",
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => kind = "connection refused",
            Err(_) => kind = "connection failed",
        }
    }
    let mut socket = socket.ok_or_else(|| unreachable(host, kind))?;
    let _ = socket.set_write_timeout(Some(IDLE_TIMEOUT));
    let Some(name) = &upstream.tls_name else {
        let _ = socket.set_read_timeout(Some(IDLE_TIMEOUT));
        return Ok(Conn::Plain(socket));
    };
    let mut tls = ClientConnection::new(Arc::clone(&shared.tls), name.clone())
        .map_err(|_| failed("TLS setup failed"))?;
    let _ = socket.set_read_timeout(Some(CONNECT_TIMEOUT));
    while tls.is_handshaking() {
        tls.complete_io(&mut socket)
            .map_err(|_| unreachable(host, "TLS handshake failed"))?;
    }
    let _ = socket.set_read_timeout(Some(IDLE_TIMEOUT));
    Ok(Conn::Tls(Box::new(StreamOwned::new(tls, socket))))
}

/// Sends the head, then the body: what came with the head, then the rest
/// from the app.
fn send(
    conn: &mut Conn,
    client: &mut TcpStream,
    upstream: &Upstream,
    head: &[u8],
    rest: &[u8],
    body_length: u64,
) -> Result<(), Stop> {
    let send_failed = |_| unreachable(&upstream.host, "send failed");
    conn.write_all(head).map_err(send_failed)?;
    let first = rest
        .len()
        .min(usize::try_from(body_length).unwrap_or(usize::MAX));
    conn.write_all(&rest[..first]).map_err(send_failed)?;
    let mut remaining = body_length - first as u64;
    let _ = client.set_read_timeout(Some(HEAD_TIMEOUT));
    let mut chunk = [0u8; 16384];
    while remaining > 0 {
        let want = chunk
            .len()
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        let n = match client.read(&mut chunk[..want]) {
            Ok(0) | Err(_) => return Err(Stop::Close("app closed during the body")),
            Ok(n) => n,
        };
        conn.write_all(&chunk[..n]).map_err(send_failed)?;
        remaining -= n as u64;
    }
    conn.flush().map_err(send_failed)
}

/// Relays the answer: its head with `Connection: close`, then the body bytes
/// as they arrive, until the service closes.
fn relay(
    conn: &mut Conn,
    client: &mut TcpStream,
    upstream: &Upstream,
    entry: &mut Entry,
) -> Result<(), Stop> {
    let host = upstream.host.as_str();
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 16384];
    let head_length = loop {
        let mut headers = [httparse::EMPTY_HEADER; HEADER_LIMIT];
        let mut parsed = httparse::Response::new(&mut headers);
        match parsed.parse(&buffer) {
            // An interim answer such as 100 Continue goes to the app as it
            // came; the final answer follows it.
            Ok(httparse::Status::Complete(length))
                if parsed.code.is_some_and(|code| (100..200).contains(&code)) =>
            {
                client
                    .write_all(&buffer[..length])
                    .map_err(|_| Stop::Close("app closed"))?;
                buffer.drain(..length);
                continue;
            }
            Ok(httparse::Status::Complete(length)) => {
                entry.status = parsed.code;
                break length;
            }
            Ok(httparse::Status::Partial) if buffer.len() < HEAD_LIMIT => {}
            _ => return Err(unreachable(host, "unreadable answer")),
        }
        match conn.read(&mut chunk) {
            Ok(0) => return Err(unreachable(host, "closed without an answer")),
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if is_timeout(&e) => return Err(unreachable(host, "timed out")),
            Err(_) => return Err(unreachable(host, "connection failed")),
        }
    };
    let mut answer = answer_head(&buffer[..head_length]);
    answer.extend_from_slice(&buffer[head_length..]);
    entry.bytes = (buffer.len() - head_length) as u64;
    client
        .write_all(&answer)
        .map_err(|_| Stop::Close("app closed"))?;
    loop {
        let n = match conn.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            // A TLS service that closes without close_notify: the app checks
            // the body's own framing.
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) if is_timeout(&e) => return Err(Stop::Close("service timed out")),
            Err(_) => return Err(Stop::Close("service connection failed")),
        };
        client
            .write_all(&chunk[..n])
            .map_err(|_| Stop::Close("app closed"))?;
        entry.bytes += n as u64;
    }
}

const WATCHING: u8 = 0;
const APP_GONE: u8 = 1;
const DONE: u8 = 2;

/// A thread that watches the app's connection while the service's answer is
/// awaited and relayed. When the app closes, it shuts down the connection to
/// the service, which ends the relay's blocked read at once. Whichever comes
/// first, the app closing or the relay ending, sets the state; dropping the
/// watch stops the thread and joins it, so it never outlives the request.
struct Watch {
    /// A clone of the app's socket, shared with the thread.
    app: Arc<TcpStream>,
    state: Arc<AtomicU8>,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    /// Starts watching, once the whole request has gone to the service.
    /// `None` when a socket cannot be cloned or the thread not started: the
    /// answer is then relayed unwatched, as it would be without this.
    fn start(client: &TcpStream, conn: &Conn) -> Option<Watch> {
        let app = Arc::new(client.try_clone().ok()?);
        let service = conn.socket().try_clone().ok()?;
        let state = Arc::new(AtomicU8::new(WATCHING));
        let thread = {
            let app = Arc::clone(&app);
            let state = Arc::clone(&state);
            thread::Builder::new()
                .spawn(move || watch(&app, &service, &state))
                .ok()?
        };
        Some(Watch {
            app,
            state,
            thread: Some(thread),
        })
    }

    /// Stops watching. True when the app closed before the relay ended.
    fn finish(mut self) -> bool {
        self.stop()
    }

    fn stop(&mut self) -> bool {
        let gone = self
            .state
            .compare_exchange(WATCHING, DONE, Ordering::SeqCst, Ordering::SeqCst)
            .is_err();
        // Ends the thread's read. The socket is shared with the handler's,
        // which reads nothing more except a refusal's drain, and that drain
        // still gets what is already queued.
        let _ = self.app.shutdown(Shutdown::Read);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        gone
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.stop();
        }
    }
}

/// The watch thread: reads the app's connection until it closes, discarding
/// what the app sends after its request, then shuts down the connection to
/// the service unless the relay ended first.
fn watch(app: &TcpStream, service: &TcpStream, state: &AtomicU8) {
    let mut reader = app;
    let mut chunk = [0u8; 4096];
    loop {
        // Once the relay has ended, stop at the next read even if the app
        // keeps sending, whatever the kernel does with bytes that arrive
        // after `Watch::stop` shut down the read side.
        if state.load(Ordering::SeqCst) != WATCHING {
            return;
        }
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(_) => {}
            // The read timeout `send` set is shared with this clone; it only
            // wakes the loop.
            Err(e) if e.kind() == ErrorKind::Interrupted || is_timeout(&e) => {}
            Err(_) => break,
        }
    }
    let first = state
        .compare_exchange(WATCHING, APP_GONE, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok();
    if first {
        let _ = service.shutdown(Shutdown::Both);
    }
}

/// The service's answer head with `Connection` and `Keep-Alive` replaced by
/// `Connection: close`.
fn answer_head(head: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(head.len() + 20);
    for line in head.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            break;
        }
        let name = line.split(|&b| b == b':').next().unwrap_or_default();
        let hop =
            name.eq_ignore_ascii_case(b"connection") || name.eq_ignore_ascii_case(b"keep-alive");
        if !hop {
            out.extend_from_slice(line);
            out.extend_from_slice(b"\r\n");
        }
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    out
}

/// Writes key-gate's own reply, a refusal or the status answer, then drains
/// what the app still sends for a moment, so closing does not reset the
/// connection before the app reads the reply.
fn answer(client: &mut TcpStream, reply: &Reply) {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n",
        reply.status,
        reply.reason,
        reply.content_type,
        reply.body.len()
    );
    if reply.no_retry {
        head.push_str("x-should-retry: false\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    head.push_str(&reply.body);
    if client.write_all(head.as_bytes()).is_err() {
        return;
    }
    let _ = client.shutdown(Shutdown::Write);
    let deadline = Instant::now() + LINGER;
    let mut chunk = [0u8; 16384];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || client.set_read_timeout(Some(left)).is_err() {
            return;
        }
        match client.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

fn is_timeout(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock)
}
