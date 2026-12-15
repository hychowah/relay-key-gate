//! The gateway, through its public interface: a bound gateway with a
//! temporary store, the test upstream and a fixed NordVPN answer, and raw
//! HTTP from a client.

mod support;

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use key_gate::gateway::{self, Settings};
use key_gate::nordvpn::Vpn;
use key_gate::services::services;
use key_gate::store;
use support::{TempDir, TestUpstream};

const ANTHROPIC_KEY: &str = "sk-ant-fake-test-key-0001";
const OPENAI_KEY: &str = "sk-proj-fake-test-key-0002";
const DEEPSEEK_KEY: &str = "sk-fake-deepseek-test-key-0003";
const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\nok";

const UNKNOWN_PASS: &str =
    "key-gate does not know this pass: it is wrong or was cancelled. No API request was sent.";
const VPN_DOWN: &str = "NordVPN is not connected, so key-gate refused the request. Connect NordVPN and try again. No API request was sent.";

fn connected() -> Vpn {
    Vpn::Connected
}

fn down() -> Vpn {
    Vpn::Down("test: not connected")
}

/// A log writer the test can read.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    /// The log once it has `lines` lines.
    fn wait_for(&self, lines: usize) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let text = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
            if text.lines().count() >= lines || Instant::now() > deadline {
                return text;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Binds a gateway whose services all go to `origin`, and runs it.
fn start(store_path: &Path, origin: &str, vpn: fn() -> Vpn) -> (SocketAddr, Log) {
    let log = Log::default();
    let services = services()
        .into_iter()
        .map(|mut service| {
            service.origin = origin.to_string();
            service
        })
        .collect();
    let settings = Settings {
        address: "127.0.0.1:0".to_string(),
        store_path: store_path.to_path_buf(),
        services,
        vpn,
        log: Box::new(log.clone()),
    };
    let gateway = gateway::bind(settings).unwrap();
    let addr = gateway.local_addr().unwrap();
    thread::spawn(move || gateway.run());
    (addr, log)
}

/// The passes `full_store` gives out, by service.
struct Passes {
    /// `example`'s.
    anthropic: String,
    /// `chat-deepseek`'s.
    deepseek: String,
    /// `chat`'s.
    openai: String,
}

/// A store with every service's key, `example` on anthropic,
/// `chat-deepseek` on deepseek and `chat` on openai.
fn full_store(path: &Path) -> Passes {
    store::set_key(path, "anthropic", ANTHROPIC_KEY).unwrap();
    store::set_key(path, "deepseek", DEEPSEEK_KEY).unwrap();
    store::set_key(path, "openai", OPENAI_KEY).unwrap();
    Passes {
        anthropic: store::add_app(path, "example", "anthropic").unwrap(),
        deepseek: store::add_app(path, "chat-deepseek", "deepseek").unwrap(),
        openai: store::add_app(path, "chat", "openai").unwrap(),
    }
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    raw: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap()
    }
}

fn parse_answer(raw: Vec<u8>) -> Answer {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut response = httparse::Response::new(&mut headers);
    let httparse::Status::Complete(length) = response.parse(&raw).unwrap() else {
        panic!("incomplete answer head");
    };
    let status = response.code.unwrap();
    let headers = response
        .headers
        .iter()
        .map(|h| {
            (
                h.name.to_string(),
                String::from_utf8_lossy(h.value).into_owned(),
            )
        })
        .collect();
    let body = raw[length..].to_vec();
    Answer {
        status,
        headers,
        body,
        raw,
    }
}

/// Sends raw bytes and reads the answer until the gateway closes.
fn send(addr: SocketAddr, request: &[u8]) -> Answer {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(request).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    parse_answer(raw)
}

/// A request with the given credential header and no body.
fn get(credential: &str) -> Vec<u8> {
    format!("GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1:3280\r\n{credential}\r\n\r\n").into_bytes()
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

#[test]
fn forwards_the_request_with_only_the_key_swapped() {
    let dir = TempDir::new("forward");
    let pass = full_store(&dir.store()).anthropic;
    let upstream = TestUpstream::answering(OK);
    let (addr, _) = start(&dir.store(), &upstream.origin(), connected);

    let body = r#"{"model":"claude-opus-5-5","max_tokens":64,"stream":true}"#;
    let kept = [
        ("anthropic-version", "2023-06-01"),
        ("anthropic-beta", "server-side-fallback-2026-07-01"),
        ("X-Stainless-Lang", "python"),
        ("content-type", "application/json"),
        ("Accept", "application/json"),
    ];
    let mut request =
        format!("POST /v1/messages?beta=true HTTP/1.1\r\nHost: {addr}\r\nx-api-key: {pass}\r\n");
    for (name, value) in kept {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str(&format!(
        "Content-Length: {}\r\nConnection: keep-alive\r\nKeep-Alive: timeout=5\r\n\r\n{body}",
        body.len()
    ));
    let answer = send(addr, request.as_bytes());

    assert_eq!(answer.status, 200);
    assert_eq!(answer.body, b"ok");
    let requests = upstream.requests();
    assert_eq!(requests.len(), 1);
    let got = &requests[0];
    assert_eq!(got.method, "POST");
    assert_eq!(got.target, "/v1/messages?beta=true");
    assert_eq!(got.body, body.as_bytes());
    assert_eq!(got.header("x-api-key"), [ANTHROPIC_KEY]);
    assert_eq!(got.header("host"), [upstream.addr.to_string()]);
    assert_eq!(got.header("connection"), ["close"]);
    assert!(got.header("keep-alive").is_empty());
    for (name, value) in kept {
        let sent = got
            .headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str());
        assert_eq!(sent, Some(value), "{name}");
    }
    // Nothing else was added: the kept headers, Content-Length, and the
    // three the gateway sets.
    assert_eq!(got.headers.len(), kept.len() + 4);
    assert!(!contains(&got.raw, &pass));
}

// The pass names the service: DeepSeek and OpenAI share the Bearer place.
#[test]
fn the_pass_names_the_service_and_must_be_in_its_place() {
    let dir = TempDir::new("routing");
    let passes = full_store(&dir.store());
    let upstream = TestUpstream::answering(OK);
    let (addr, log) = start(&dir.store(), &upstream.origin(), connected);

    for pass in [&passes.openai, &passes.deepseek] {
        let answer = send(addr, &get(&format!("Authorization: Bearer {pass}")));
        assert_eq!(answer.status, 200);
    }
    let requests = upstream.requests();
    assert_eq!(requests.len(), 2);
    for (got, key, pass) in [
        (&requests[0], OPENAI_KEY, &passes.openai),
        (&requests[1], DEEPSEEK_KEY, &passes.deepseek),
    ] {
        assert_eq!(got.header("authorization"), [format!("Bearer {key}")]);
        assert!(!contains(&got.raw, pass));
    }
    let text = log.wait_for(2);
    assert!(text.contains("chat openai GET /v1/models 200 "), "{text}");
    assert!(
        text.contains("chat-deepseek deepseek GET /v1/models 200 "),
        "{text}"
    );

    // A pass where its service does not take its key.
    for credential in [
        format!("Authorization: Bearer {}", passes.anthropic),
        format!("x-api-key: {}", passes.openai),
        format!("x-api-key: {}", passes.deepseek),
    ] {
        let answer = send(addr, &get(&credential));
        assert_eq!(answer.status, 401, "{credential}");
        assert_eq!(answer.text(), UNKNOWN_PASS);
    }
    assert_eq!(upstream.requests().len(), 2);
}

#[test]
fn streams_each_event_before_the_next_is_sent() {
    let dir = TempDir::new("stream");
    let pass = full_store(&dir.store()).anthropic;
    let head = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\n\
        Transfer-Encoding: chunked\r\nConnection: keep-alive\r\nKeep-Alive: timeout=5\r\n\r\n";
    let (upstream, events) = TestUpstream::streaming(head);
    let (addr, _) = start(&dir.store(), &upstream.origin(), connected);

    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .write_all(&get(&format!("x-api-key: {pass}")))
        .unwrap();

    let chunks: Vec<Vec<u8>> = [
        "event: message_start\ndata: {\"type\":\"message_start\"}\n\n",
        "event: content_block_delta\ndata: {\"text\":\"Hello\"}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    ]
    .iter()
    .map(|event| format!("{:x}\r\n{event}\r\n", event.len()).into_bytes())
    .collect();
    let mut received = Vec::new();
    for chunk in &chunks {
        events.send(chunk.clone()).unwrap();
        // This event must arrive while the next one is still unsent.
        while !received.ends_with(chunk) {
            let mut buffer = [0u8; 4096];
            let n = stream
                .read(&mut buffer)
                .expect("the event arrives before the next is sent");
            assert!(n > 0, "closed before the event arrived");
            received.extend_from_slice(&buffer[..n]);
        }
    }
    events.send(b"0\r\n\r\n".to_vec()).unwrap();
    drop(events);
    stream.read_to_end(&mut received).unwrap();

    let mut expected =
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\n\
        Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
            .to_vec();
    for chunk in &chunks {
        expected.extend_from_slice(chunk);
    }
    expected.extend_from_slice(b"0\r\n\r\n");
    assert_eq!(
        String::from_utf8(received).unwrap(),
        String::from_utf8(expected).unwrap()
    );
}

// An error answer comes back unchanged too.
#[test]
fn relays_an_error_answer_unchanged() {
    let dir = TempDir::new("error-answer");
    let pass = full_store(&dir.store()).anthropic;
    let body = r#"{"type":"error","error":{"type":"rate_limit_error"}}"#;
    let upstream_answer = format!(
        "HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\nretry-after: 7\r\n\
         request-id: req_test\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    let upstream = TestUpstream::answering(upstream_answer.as_bytes());
    let (addr, _) = start(&dir.store(), &upstream.origin(), connected);

    let answer = send(addr, &get(&format!("x-api-key: {pass}")));
    let expected = upstream_answer.replacen("\r\n\r\n", "\r\nConnection: close\r\n\r\n", 1);
    assert_eq!(String::from_utf8(answer.raw).unwrap(), expected);
}

// An interim answer passes through, and the final one closes.
#[test]
fn relays_an_interim_answer_then_the_final_one() {
    let dir = TempDir::new("interim");
    let pass = full_store(&dir.store()).anthropic;
    let upstream = TestUpstream::answering(
        b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nConnection: keep-alive\r\nContent-Length: 2\r\n\r\nok",
    );
    let (addr, log) = start(&dir.store(), &upstream.origin(), connected);

    let request = format!(
        "POST /v1/messages HTTP/1.1\r\nx-api-key: {pass}\r\nExpect: 100-continue\r\nContent-Length: 2\r\n\r\n{{}}"
    );
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    assert_eq!(
        String::from_utf8(raw).unwrap(),
        "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
    );
    assert!(log.wait_for(1).contains("POST /v1/messages 200 2 "));
}

#[test]
fn refuses_wrong_missing_and_cancelled_passes() {
    let dir = TempDir::new("passes");
    full_store(&dir.store());
    let cancelled = store::add_app(&dir.store(), "old-app", "anthropic").unwrap();
    store::cancel_app(&dir.store(), "old-app").unwrap();
    let upstream = TestUpstream::answering(OK);
    let (addr, _) = start(&dir.store(), &upstream.origin(), connected);

    let wrong = format!("x-api-key: kg_{}", "0".repeat(64));
    let missing = "Accept: application/json".to_string();
    let cancelled = format!("x-api-key: {cancelled}");
    for credential in [wrong, missing, cancelled] {
        let answer = send(addr, &get(&credential));
        assert_eq!(answer.status, 401, "{credential}");
        assert_eq!(answer.text(), UNKNOWN_PASS);
        assert_eq!(answer.header("x-should-retry"), None);
    }
    assert!(upstream.requests().is_empty());
}

#[test]
fn refuses_with_the_vpn_text_when_nordvpn_is_down() {
    let dir = TempDir::new("vpn");
    let pass = full_store(&dir.store()).anthropic;
    let upstream = TestUpstream::answering(OK);
    let (addr, _) = start(&dir.store(), &upstream.origin(), down);

    let body = r#"{"model":"claude-opus-5-5"}"#;
    let request = format!(
        "POST /v1/messages?beta=true HTTP/1.1\r\nHost: {addr}\r\nx-api-key: {pass}\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let answer = send(addr, request.as_bytes());
    assert_eq!(answer.status, 503);
    assert_eq!(answer.text(), VPN_DOWN);
    assert_eq!(answer.header("x-should-retry"), Some("false"));
    assert_eq!(
        answer.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert!(upstream.requests().is_empty());
}

#[test]
fn refuses_when_the_store_holds_no_key_for_the_service() {
    let dir = TempDir::new("no-key");
    let pass = store::add_app(&dir.store(), "example", "anthropic").unwrap();
    let upstream = TestUpstream::answering(OK);
    let (addr, _) = start(&dir.store(), &upstream.origin(), connected);

    let answer = send(addr, &get(&format!("x-api-key: {pass}")));
    assert_eq!(answer.status, 503);
    assert_eq!(
        answer.text(),
        "key-gate holds no anthropic key yet; set it with: sudo key-gate set-key anthropic. No API request was sent."
    );
    assert_eq!(answer.header("x-should-retry"), Some("false"));
    assert!(upstream.requests().is_empty());
}

#[test]
fn answers_502_when_the_service_is_unreachable() {
    let dir = TempDir::new("unreachable");
    let pass = full_store(&dir.store()).anthropic;
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let (addr, _) = start(&dir.store(), &format!("http://{closed}"), connected);

    let answer = send(addr, &get(&format!("x-api-key: {pass}")));
    assert_eq!(answer.status, 502);
    assert_eq!(
        answer.text(),
        "key-gate could not reach 127.0.0.1 (connection refused)."
    );
    assert_eq!(answer.header("x-should-retry"), None);
}

#[test]
fn refuses_unreadable_requests_and_bodies_without_content_length() {
    let dir = TempDir::new("unreadable");
    let pass = full_store(&dir.store()).anthropic;
    let upstream = TestUpstream::answering(OK);
    let (addr, _) = start(&dir.store(), &upstream.origin(), connected);

    let chunked = format!(
        "POST /v1/messages HTTP/1.1\r\nx-api-key: {pass}\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{{}}\r\n0\r\n\r\n"
    );
    let many_headers = format!("GET / HTTP/1.1\r\n{}\r\n", "x-filler: 1\r\n".repeat(101));
    let cases = [
        ("NOT HTTP AT ALL\r\n\r\n".to_string(), "malformed head"),
        (chunked, "body without Content-Length"),
        (many_headers, "too many headers"),
    ];
    for (request, kind) in cases {
        let answer = send(addr, request.as_bytes());
        assert_eq!(answer.status, 400, "{kind}");
        assert_eq!(
            answer.text(),
            format!("key-gate could not read this request ({kind}). No API request was sent.")
        );
        assert_eq!(answer.header("x-should-retry"), Some("false"));
    }
    assert!(upstream.requests().is_empty());
}

// A pass in one service's place and a value in another's.
#[test]
fn refuses_credentials_in_more_than_one_place() {
    let dir = TempDir::new("two-places");
    let pass = full_store(&dir.store()).anthropic;
    let upstream = TestUpstream::answering(OK);
    let (addr, _) = start(&dir.store(), &upstream.origin(), connected);

    let answer = send(
        addr,
        &get(&format!(
            "x-api-key: {pass}\r\nAuthorization: Bearer anything"
        )),
    );
    assert_eq!(answer.status, 400);
    assert_eq!(
        answer.text(),
        "key-gate could not read this request (credentials in more than one place). No API request was sent."
    );
    assert_eq!(answer.header("x-should-retry"), Some("false"));
    assert!(upstream.requests().is_empty());
}

#[test]
fn log_holds_no_pass_key_or_query() {
    let dir = TempDir::new("log");
    let Passes {
        anthropic: pass,
        openai: chat,
        ..
    } = full_store(&dir.store());
    let upstream = TestUpstream::answering(OK);
    let (addr, log) = start(&dir.store(), &upstream.origin(), connected);

    let request = format!(
        "POST /v1/messages?beta=true&q=private HTTP/1.1\r\nx-api-key: {pass}\r\nContent-Length: 2\r\n\r\n{{}}"
    );
    assert_eq!(send(addr, request.as_bytes()).status, 200);
    assert_eq!(
        send(addr, &get(&format!("Authorization: Bearer {chat}"))).status,
        200
    );
    assert_eq!(send(addr, &get(&format!("x-api-key: {pass}x"))).status, 401);
    let text = log.wait_for(3);

    assert_eq!(text.lines().count(), 3, "{text}");
    for secret in [
        pass.as_str(),
        chat.as_str(),
        ANTHROPIC_KEY,
        OPENAI_KEY,
        "beta=true",
        "private",
        "?",
    ] {
        assert!(!text.contains(secret), "the log holds {secret:?}");
    }
    assert!(
        text.contains("example anthropic POST /v1/messages 200 2 "),
        "{text}"
    );
    assert!(text.contains("chat openai GET /v1/models 200 2 "), "{text}");
    // An unknown pass names no app and no service.
    assert!(text.contains("- - GET /v1/models 401 0 "), "{text}");
}

// key-gate's own answer: after the pass check, without the key, NordVPN or
// the service.
#[test]
fn answers_the_status_itself_whatever_nordvpn_says() {
    let dir = TempDir::new("status");
    let path = dir.store();
    store::set_key(&path, "deepseek", DEEPSEEK_KEY).unwrap();
    let deepseek = store::add_app(&path, "chat-deepseek", "deepseek").unwrap();
    let openai = store::add_app(&path, "chat", "openai").unwrap();
    let upstream = TestUpstream::answering(OK);

    for vpn in [connected as fn() -> Vpn, down] {
        let (addr, log) = start(&path, &upstream.origin(), vpn);
        let status = |credential: &str| {
            let request =
                format!("GET /key-gate/status HTTP/1.1\r\nHost: {addr}\r\n{credential}\r\n\r\n");
            send(addr, request.as_bytes())
        };

        let answer = status(&format!("Authorization: Bearer {deepseek}"));
        assert_eq!(answer.status, 200);
        assert_eq!(answer.header("content-type"), Some("application/json"));
        assert_eq!(answer.header("x-should-retry"), None);
        assert_eq!(answer.text(), r#"{"service":"deepseek","key_set":true}"#);

        let answer = status(&format!("Authorization: Bearer {openai}"));
        assert_eq!(answer.status, 200);
        assert_eq!(answer.text(), r#"{"service":"openai","key_set":false}"#);

        // Any method, and the path without its query.
        let request = format!(
            "POST /key-gate/status?x=1 HTTP/1.1\r\nAuthorization: Bearer {deepseek}\r\n\
             Content-Length: 2\r\n\r\n{{}}"
        );
        let answer = send(addr, request.as_bytes());
        assert_eq!(answer.text(), r#"{"service":"deepseek","key_set":true}"#);

        let answer = status(&format!("Authorization: Bearer kg_{}", "0".repeat(64)));
        assert_eq!(answer.status, 401);
        assert_eq!(answer.text(), UNKNOWN_PASS);

        let text = log.wait_for(4);
        assert!(
            text.contains("chat-deepseek deepseek GET /key-gate/status 200 0 "),
            "{text}"
        );
        for secret in [deepseek.as_str(), openai.as_str(), DEEPSEEK_KEY] {
            assert!(!text.contains(secret), "the log holds {secret:?}");
        }
    }
    assert!(upstream.requests().is_empty());
}

/// Sends `request` and returns the open connection once the test upstream
/// has received the request.
fn sent(addr: SocketAddr, request: &[u8], upstream: &TestUpstream) -> TcpStream {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(request).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while upstream.requests().is_empty() {
        assert!(
            Instant::now() < deadline,
            "the request never reached the upstream"
        );
        thread::sleep(Duration::from_millis(10));
    }
    stream
}

// App gone: the service has not answered yet.
#[test]
fn drops_the_service_request_when_the_app_closes_while_waiting() {
    let dir = TempDir::new("gone-waiting");
    let pass = full_store(&dir.store()).anthropic;
    let (upstream, closed) = TestUpstream::silent(b"");
    let (addr, log) = start(&dir.store(), &upstream.origin(), connected);

    let request =
        format!("POST /v1/messages HTTP/1.1\r\nx-api-key: {pass}\r\nContent-Length: 2\r\n\r\n{{}}");
    drop(sent(addr, request.as_bytes(), &upstream));
    closed
        .recv_timeout(Duration::from_secs(1))
        .expect("the upstream connection closes within 1 s of the app's");
    let text = log.wait_for(1);
    assert!(
        text.contains("example anthropic POST /v1/messages - 0 "),
        "{text}"
    );
    assert!(text.trim_end().ends_with(" app closed"), "{text}");
}

// App gone: closing only the sending side counts, and nothing is written.
#[test]
fn an_app_that_closes_its_sending_side_counts_as_gone() {
    let dir = TempDir::new("gone-half");
    let pass = full_store(&dir.store()).anthropic;
    let (upstream, closed) = TestUpstream::silent(b"");
    let (addr, log) = start(&dir.store(), &upstream.origin(), connected);

    let mut stream = sent(addr, &get(&format!("x-api-key: {pass}")), &upstream);
    stream.shutdown(Shutdown::Write).unwrap();
    closed
        .recv_timeout(Duration::from_secs(1))
        .expect("the upstream connection closes within 1 s of the app's");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    assert!(raw.is_empty(), "key-gate wrote {} bytes", raw.len());
    assert!(log.wait_for(1).trim_end().ends_with(" app closed"));
}

// App gone: mid-stream, while the service is silent.
#[test]
fn drops_the_service_request_when_the_app_closes_mid_stream() {
    let dir = TempDir::new("gone-stream");
    let pass = full_store(&dir.store()).anthropic;
    let event = "event: ping\ndata: {}\n\n";
    let chunk = format!("{:x}\r\n{event}\r\n", event.len());
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
        Transfer-Encoding: chunked\r\n\r\n";
    let (upstream, closed) = TestUpstream::silent(format!("{head}{chunk}").as_bytes());
    let (addr, log) = start(&dir.store(), &upstream.origin(), connected);

    let mut stream = sent(addr, &get(&format!("x-api-key: {pass}")), &upstream);
    let mut received = Vec::new();
    while !contains(&received, &chunk) {
        let mut buffer = [0u8; 4096];
        let n = stream.read(&mut buffer).expect("the chunk arrives");
        assert!(n > 0, "closed before the chunk arrived");
        received.extend_from_slice(&buffer[..n]);
    }
    drop(stream);
    closed
        .recv_timeout(Duration::from_secs(1))
        .expect("the upstream connection closes within 1 s of the app's");
    let text = log.wait_for(1);
    assert!(
        text.contains(&format!(
            "example anthropic GET /v1/models 200 {} ",
            chunk.len()
        )),
        "{text}"
    );
    assert!(text.trim_end().ends_with(" app closed"), "{text}");
}

// An app that keeps sending after its request still gets the whole answer,
// and the connection still ends when the answer does.
#[test]
fn an_app_that_keeps_sending_still_gets_the_end_of_the_answer() {
    let dir = TempDir::new("keeps-sending");
    let pass = full_store(&dir.store()).anthropic;
    let upstream = TestUpstream::answering(OK);
    let (addr, _) = start(&dir.store(), &upstream.origin(), connected);

    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .write_all(&get(&format!("x-api-key: {pass}")))
        .unwrap();
    let mut writer = stream.try_clone().unwrap();
    let chatter = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let more = [b'x'; 65536];
        while Instant::now() < deadline && writer.write_all(&more).is_ok() {}
    });

    let mut raw = Vec::new();
    let mut buffer = [0u8; 4096];
    let ended = loop {
        match stream.read(&mut buffer) {
            Ok(0) => break true,
            Ok(n) => raw.extend_from_slice(&buffer[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                break false;
            }
            // A reset after the answer: key-gate closed with unread bytes.
            Err(_) => break true,
        }
    };
    assert!(ended, "the connection did not end with the answer");
    assert!(raw.ends_with(b"\r\n\r\nok"), "{raw:?}");
    drop(stream);
    chatter.join().unwrap();
}
