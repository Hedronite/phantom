//! The HTTP API end to end: a real `serve` process, a real socket, and the
//! sixteen negative probes `G1-1`..`G1-16` from the W23 `G1a` brief, plus
//! command-line parity on every read route.
//!
//! Each test builds its own data directory and its own copy of
//! `fixtures/impact`, indexes it with the binary, starts `serve`, and talks
//! HTTP/1.1 to it with `std::os::unix::net`. Nothing here reads or writes
//! the developer's data directory: every child gets `PHANTOM_FRACTAL_DATA`.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_phantom-fractal");
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures");

/// A temp directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = scratch_root().join(format!(
            "phantom-api-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        drop(fs::remove_dir_all(&path));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path.canonicalize().expect("canonical temp dir"))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

/// Copies `from` to `to`, recursively.
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create dir");
    for entry in fs::read_dir(from).expect("read fixture dir") {
        let entry = entry.expect("fixture entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
}

/// A short scratch root: a socket path must fit the platform's `sun_path`,
/// and the system temp directory can be long enough to use that up.
fn scratch_root() -> PathBuf {
    PathBuf::from("/tmp")
}

/// The transport a test server listens on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Transport {
    /// A Unix domain socket.
    Unix,
    /// Loopback TCP with the token.
    Tcp,
}

/// One field of a JSON value, by JSON pointer.
fn at<'a>(value: &'a Value, pointer: &str) -> Option<&'a Value> {
    value.pointer(pointer)
}

/// A running `serve`, its data directory, and its repo key.
struct Server {
    child: Child,
    temp: Option<TempDir>,
    data: PathBuf,
    socket: PathBuf,
    repo: PathBuf,
    key: String,
    port: Option<u16>,
}

impl Server {
    /// A server over `fixtures/impact`, on a Unix socket.
    fn start(label: &str, flags: &[&str]) -> Self {
        Self::start_with(label, flags, Transport::Unix)
    }

    fn start_with(label: &str, flags: &[&str], transport: Transport) -> Self {
        let temp = TempDir::new(label);
        let repo = temp.path().join("repo");
        copy_tree(&Path::new(FIXTURES).join("impact"), &repo);
        let data = temp.path().join("data");
        fs::create_dir_all(&data).expect("create data dir");
        index(&repo, &data);
        Self::with_built(label, temp, repo, data, flags, transport)
    }

    /// A server over a tree written by the test.
    fn start_written(label: &str, files: &[(&str, &str)], flags: &[&str]) -> Self {
        let temp = TempDir::new(label);
        let repo = temp.path().join("repo");
        for (name, content) in files {
            let path = repo.join(name);
            fs::create_dir_all(path.parent().expect("parent")).expect("create dirs");
            fs::write(&path, content).expect("write file");
        }
        let data = temp.path().join("data");
        fs::create_dir_all(&data).expect("create data dir");
        index(&repo, &data);
        Self::with_built(label, temp, repo, data, flags, Transport::Unix)
    }

    /// Spawns `serve` for an already indexed tree.
    fn with_built(
        _label: &str,
        temp: TempDir,
        repo: PathBuf,
        data: PathBuf,
        flags: &[&str],
        transport: Transport,
    ) -> Self {
        let key = first_key(&data);
        let socket = temp.path().join("run").join("api.sock");
        let mut command = Command::new(BIN);
        command.arg("serve");
        let mut port = None;
        if transport == Transport::Tcp {
            let chosen = free_port();
            port = Some(chosen);
            command.arg("--port").arg(chosen.to_string());
        } else {
            command.arg("--socket").arg(&socket);
        }
        for flag in flags {
            command.arg(flag);
        }
        let child = command
            .env("PHANTOM_FRACTAL_DATA", &data)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn serve");
        match port {
            Some(port) => wait_for_port(port),
            None => wait_for_socket(&socket),
        }
        Self {
            child,
            temp: Some(temp),
            data,
            socket,
            repo,
            key,
            port,
        }
    }

    /// One request, as raw bytes, on a fresh connection.
    fn raw(&self, request: &str) -> Answer {
        match self.port {
            Some(port) => {
                let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect tcp");
                stream
                    .set_read_timeout(Some(Duration::from_secs(120)))
                    .expect("timeout");
                exchange(stream, request)
            }
            None => {
                let stream = UnixStream::connect(&self.socket).expect("connect unix");
                stream
                    .set_read_timeout(Some(Duration::from_secs(120)))
                    .expect("timeout");
                exchange(stream, request)
            }
        }
    }

    /// One request with a body.
    fn call(&self, method: &str, target: &str, body: &str) -> Answer {
        self.call_with(method, target, body, &[])
    }

    /// One request with a body and extra headers.
    fn call_with(
        &self,
        method: &str,
        target: &str,
        body: &str,
        headers: &[(&str, &str)],
    ) -> Answer {
        let mut request = format!("{method} {target} HTTP/1.1\r\nhost: localhost\r\n");
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str(&format!("content-length: {}\r\n\r\n", body.len()));
        request.push_str(body);
        self.raw(&request)
    }

    fn get(&self, target: &str) -> Answer {
        self.raw(&format!("GET {target} HTTP/1.1\r\nhost: localhost\r\n\r\n"))
    }

    /// A `GET` with an `Authorization` value.
    fn get_with(&self, target: &str, authorization: &str) -> Answer {
        self.raw(&format!(
            "GET {target} HTTP/1.1\r\nhost: localhost\r\nauthorization: {authorization}\r\n\r\n"
        ))
    }

    /// The token a TCP listener requires.
    fn token(&self) -> String {
        fs::read_to_string(self.data.join("run").join("token"))
            .expect("token file")
            .trim()
            .to_owned()
    }

    /// The envelope a command line run prints, with `--repo`.
    fn cli(&self, args: &[&str]) -> String {
        String::from_utf8(self.cli_output(args).stdout).expect("utf-8 stdout")
    }

    /// A command line run with `--repo`.
    fn cli_output(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(args)
            .arg("--repo")
            .arg(&self.repo)
            .env("PHANTOM_FRACTAL_DATA", &self.data)
            .output()
            .expect("run the command line")
    }

    /// A command line run with no `--repo`.
    fn cli_plain(&self, args: &[&str]) -> String {
        let output = Command::new(BIN)
            .args(args)
            .env("PHANTOM_FRACTAL_DATA", &self.data)
            .output()
            .expect("run the command line");
        String::from_utf8(output.stdout).expect("utf-8 stdout")
    }

    /// The keyed path prefix.
    fn path(&self, rest: &str) -> String {
        format!("/v1/repos/{}/{}", self.key, rest)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

/// Indexes `repo` into `data`.
fn index(repo: &Path, data: &Path) {
    let output = Command::new(BIN)
        .arg("index")
        .arg(repo)
        .env("PHANTOM_FRACTAL_DATA", data)
        .output()
        .expect("run index");
    assert!(
        output.status.success(),
        "index failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The first registry key in `data`.
fn first_key(data: &Path) -> String {
    let output = Command::new(BIN)
        .arg("repos")
        .env("PHANTOM_FRACTAL_DATA", data)
        .output()
        .expect("run repos");
    let envelope: Value = serde_json::from_slice(&output.stdout).expect("repos envelope");
    at(&envelope, "/data/repos/0/key")
        .and_then(Value::as_str)
        .expect("one key")
        .to_owned()
}

/// A free loopback port.
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("probe port");
    listener.local_addr().expect("addr").port()
}

fn wait_for_socket(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline {
        if UnixStream::connect(path).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        UnixStream::connect(path).is_ok(),
        "{} never accepted",
        path.display()
    );
}

fn wait_for_port(port: u16) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_ok(),
        "port {port} never accepted"
    );
}

/// Writes `request`, reads one response, and closes.
fn exchange(stream: impl Read + Write, request: &str) -> Answer {
    let mut stream = stream;
    drop(stream.write_all(request.as_bytes()));
    drop(stream.flush());
    let mut reader = BufReader::new(stream);
    read_answer(&mut reader)
}

/// One parsed response.
struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("the body is JSON")
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(seen, _)| seen == name)
            .map(|(_, value)| value.as_str())
    }

    /// The envelope's error kind, when the reply is a failure.
    fn kind(&self) -> Option<String> {
        let envelope = self.json();
        at(&envelope, "/error/kind")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }
}

/// Reads a status line, headers and body.
fn read_answer(reader: &mut impl BufRead) -> Answer {
    let mut status_line = String::new();
    reader.read_line(&mut status_line).expect("status line");
    let status: u16 = status_line
        .split(' ')
        .nth(1)
        .expect("a status code")
        .parse()
        .expect("a numeric status");
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).expect("header") == 0 {
            break;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        let (name, value) = line.split_once(':').expect("a header with a colon");
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    let mut body = String::new();
    reader.read_to_string(&mut body).expect("body");
    Answer {
        status,
        headers,
        body,
    }
}

/// Percent-encodes every byte that is not unreserved.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The first hit name `find` reports for `query`.
fn find_name(server: &Server, query: &str) -> String {
    let envelope: Value =
        serde_json::from_str(&server.cli(&["find", query])).expect("find envelope");
    at(&envelope, "/data/hits/0/name")
        .and_then(Value::as_str)
        .expect("a hit")
        .to_owned()
}

#[test]
fn g1_1_the_caps_come_before_the_allocation() {
    let server = Server::start("caps", &[]);
    let long_line = format!("GET /v1/health{} HTTP/1.1\r\n\r\n", "a".repeat(9000));
    assert_eq!(server.raw(&long_line).status, 400);

    let mut many = String::from("GET /v1/health HTTP/1.1\r\n");
    for index in 0..70 {
        many.push_str(&format!("x-{index}: y\r\n"));
    }
    many.push_str("\r\n");
    let answer = server.raw(&many);
    assert_eq!(answer.status, 431, "{}", answer.body);
    assert_eq!(answer.kind().as_deref(), Some("usage"));

    let body = "a".repeat(1024 * 1024 + 1);
    let request = format!(
        "POST {} HTTP/1.1\r\ncontent-length: {}\r\n\r\n",
        server.path("facts"),
        body.len()
    );
    let stream = UnixStream::connect(&server.socket).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(120)))
        .expect("timeout");
    let mut stream = stream;
    stream.write_all(request.as_bytes()).expect("write head");
    let mut reader = BufReader::new(stream);
    let answer = read_answer(&mut reader);
    assert_eq!(answer.status, 413, "{}", answer.body);
    assert_eq!(answer.kind().as_deref(), Some("usage"));
}

#[test]
fn g1_2_transfer_encoding_and_expect_are_refused() {
    let server = Server::start("framing", &[]);
    let chunked = server.raw(&format!(
        "POST {} HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n",
        server.path("facts")
    ));
    assert_eq!(chunked.status, 400, "{}", chunked.body);
    let expect = server.raw(&format!(
        "POST {} HTTP/1.1\r\nexpect: 100-continue\r\n\r\n",
        server.path("facts")
    ));
    assert_eq!(expect.status, 501, "{}", expect.body);
}

#[test]
fn g1_3_a_slow_client_does_not_hold_the_pool() {
    let server = Server::start("slow", &[]);
    let mut slow = UnixStream::connect(&server.socket).expect("connect");
    slow.write_all(b"GET /v1/health HTTP/1.1\r\n")
        .expect("write half a request");
    let answer = server.get("/v1/health");
    assert_eq!(answer.status, 200, "{}", answer.body);
    drop(slow.shutdown(std::net::Shutdown::Both));
}

#[test]
fn g1_4_a_separator_or_nul_escape_is_refused() {
    let server = Server::start("traversal", &[]);
    for target in [
        server.path("symbols/..%2f..%2fetc%2fpasswd"),
        server.path("symbols/a%00b"),
        server.path("symbols/a%5cb"),
        server.path("symbols/.."),
        server.path("symbols//a"),
        "/v1/repos/../etc".to_owned(),
    ] {
        let answer = server.get(&target);
        assert_eq!(answer.status, 400, "{target}: {}", answer.body);
        assert_eq!(answer.kind().as_deref(), Some("usage"), "{target}");
    }
}

#[test]
fn g1_5_a_query_is_fail_closed() {
    let server = Server::start("query", &[]);
    let duplicate = server.get(&format!("/v1/repos/{}/symbols?q=a&q=b", server.key));
    assert_eq!(duplicate.status, 400, "{}", duplicate.body);
    let unknown = server.get("/v1/health?bogus=1");
    assert_eq!(unknown.status, 400, "{}", unknown.body);
    let nameless = server.get("/v1/health?=1");
    assert_eq!(nameless.status, 400, "{}", nameless.body);
    let valueless = server.get("/v1/health?bogus");
    assert_eq!(valueless.status, 400, "{}", valueless.body);
}

#[test]
fn g1_6_a_wildcard_port_is_refused_before_the_token_exists() {
    let temp = TempDir::new("port-zero");
    let data = temp.path().join("data");
    fs::create_dir_all(&data).expect("data dir");
    let output = Command::new(BIN)
        .args(["serve", "--port", "0"])
        .env("PHANTOM_FRACTAL_DATA", &data)
        .output()
        .expect("run serve");
    assert_eq!(output.status.code(), Some(1));
    let envelope: Value = serde_json::from_slice(&output.stdout).expect("envelope");
    assert_eq!(at(&envelope, "/ok"), Some(&Value::Bool(false)));
    assert_eq!(
        at(&envelope, "/error/kind").and_then(Value::as_str),
        Some("usage")
    );
    assert!(
        !data.join("run").join("token").exists(),
        "a refused bind wrote a token"
    );
}

#[test]
fn g1_7_the_bearer_token_is_required_and_checked() {
    let server = Server::start_with("token", &[], Transport::Tcp);
    let token = server.token();
    assert_eq!(token.len(), 64, "32 random bytes in hex");
    assert!(
        token.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{token}"
    );
    let mode = fs::metadata(server.data.join("run").join("token"))
        .expect("stat")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    let missing = server.get("/v1/health");
    assert_eq!(missing.status, 401, "{}", missing.body);
    assert_eq!(missing.header("www-authenticate"), Some("Bearer"));
    assert_eq!(missing.kind().as_deref(), Some("usage"));
    assert!(missing.body.contains("\"ok\":false"), "{}", missing.body);

    let malformed = server.get_with("/v1/health", "Basic abc");
    assert_eq!(malformed.status, 401, "{}", malformed.body);
    let wrong = server.get_with("/v1/health", "Bearer 0000");
    assert_eq!(wrong.status, 401, "{}", wrong.body);
    let short = server.get_with("/v1/health", &format!("Bearer {}", &token[..32]));
    assert_eq!(short.status, 401, "{}", short.body);
    let long = server.get_with("/v1/health", &format!("Bearer {token}00"));
    assert_eq!(long.status, 401, "{}", long.body);

    let ok = server.get_with("/v1/health", &format!("Bearer {token}"));
    assert_eq!(ok.status, 200, "{}", ok.body);
    assert!(ok.body.contains("\"schema\":1"), "{}", ok.body);
}

#[test]
fn g1_8_a_closed_gate_is_403_and_never_a_success() {
    let server = Server::start("gates", &[]);
    for (method, path, body) in [
        ("POST", server.path("index"), ""),
        (
            "POST",
            server.path("edits"),
            r#"{"op":"replace","symbol":"one","body":"x","dry_run":true}"#,
        ),
        ("GET", server.path("checkpoints"), ""),
        ("DELETE", format!("/v1/repos/{}", server.key), ""),
    ] {
        let answer = server.call(method, &path, body);
        assert_eq!(answer.status, 403, "{method} {path}: {}", answer.body);
        assert_eq!(answer.kind().as_deref(), Some("usage"), "{method} {path}");
        assert!(
            answer.body.contains("\"ok\":false"),
            "{method} {path}: {}",
            answer.body
        );
    }
}

#[test]
fn g1_9_a_second_server_on_the_same_socket_is_refused() {
    let server = Server::start("second", &[]);
    let output = Command::new(BIN)
        .arg("serve")
        .arg("--socket")
        .arg(&server.socket)
        .env("PHANTOM_FRACTAL_DATA", &server.data)
        .output()
        .expect("run the second serve");
    assert_eq!(output.status.code(), Some(4), "lock held is exit 4");
    let envelope: Value = serde_json::from_slice(&output.stdout).expect("envelope");
    assert_eq!(
        at(&envelope, "/error/kind").and_then(Value::as_str),
        Some("lock_held")
    );
    assert_eq!(
        server.get("/v1/health").status,
        200,
        "the first still answers"
    );
}

#[test]
fn g1_10_a_stale_socket_is_cleared_and_modes_are_private() {
    let mut server = Server::start("stale", &[]);
    let socket = server.socket.clone();
    let parent = socket.parent().expect("parent").to_path_buf();
    assert_eq!(
        fs::metadata(&parent).expect("dir").permissions().mode() & 0o777,
        0o700,
        "the run directory is 0700"
    );
    assert_eq!(
        fs::metadata(&socket).expect("socket").permissions().mode() & 0o777,
        0o600,
        "the socket is 0600"
    );
    drop(server.child.kill());
    drop(server.child.wait());
    assert!(socket.exists(), "the socket file is left behind");
    let temp = server.temp.take().expect("owns its temp dir");
    let data = server.data.clone();
    let repo = server.repo.clone();
    let key = server.key.clone();
    let restarted = Server::with_built("stale-2", temp, repo, data, &[], Transport::Unix);
    assert_eq!(restarted.key, key);
    let answer = restarted.get("/v1/health");
    assert_eq!(answer.status, 200, "{}", answer.body);
}

#[test]
fn g1_11_a_held_writer_lock_is_423() {
    let server = Server::start("locked", &["--allow-index"]);
    let mut watch = Command::new(BIN)
        .arg("watch")
        .arg("--repo")
        .arg(&server.repo)
        .env("PHANTOM_FRACTAL_DATA", &server.data)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn watch");
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut status = 0;
    while Instant::now() < deadline {
        let answer = server.call("POST", &server.path("index"), "");
        status = answer.status;
        if status == 423 {
            assert_eq!(
                answer.kind().as_deref(),
                Some("lock_held"),
                "{}",
                answer.body
            );
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    drop(watch.kill());
    drop(watch.wait());
    assert_eq!(status, 423, "the held lock was never reported");
}

#[test]
fn g1_12_a_status_follows_the_error_kind() {
    let server = Server::start("statuses", &[]);
    let usage = server.get("/v1/health?bogus=1");
    assert_eq!(usage.status, 400);
    let missing = server.get("/v1/repos/absent-00000000/status");
    assert_eq!(missing.status, 404, "{}", missing.body);
    assert_eq!(missing.kind().as_deref(), Some("not_found"));
    let path_key = server.get("/v1/repos/not-a-key/status");
    assert_eq!(path_key.status, 400, "{}", path_key.body);

    let ambiguous = Server::start_written(
        "ambiguous",
        &[
            ("src/lib.rs", "mod a;\nmod b;\n"),
            ("src/a.rs", "pub fn dup() -> u32 { 1 }\n"),
            ("src/b.rs", "pub fn dup() -> u32 { 2 }\n"),
        ],
        &[],
    );
    let cli = ambiguous.cli_output(&["show", "dup"]);
    assert_eq!(
        cli.status.code(),
        Some(6),
        "the command line finds the name ambiguous"
    );
    let answer = ambiguous.get(&ambiguous.path("symbols/dup"));
    assert_eq!(answer.status, 409, "{}", answer.body);
    assert_eq!(answer.kind().as_deref(), Some("ambiguous"));
}

#[test]
fn g1_13_health_is_200_with_a_broken_data_directory() {
    let server = Server::start("broken", &[]);
    let database = fs::read_dir(server.data.join("repos"))
        .expect("repos dir")
        .next()
        .expect("one index")
        .expect("entry")
        .path()
        .join("graph.db");
    fs::write(&database, b"not a database").expect("corrupt the index");
    let answer = server.get("/v1/health");
    assert_eq!(answer.status, 200, "{}", answer.body);
    let envelope = answer.json();
    assert_eq!(
        at(&envelope, "/ok"),
        Some(&Value::Bool(true)),
        "the route ran"
    );
    assert_eq!(
        at(&envelope, "/data/ok"),
        Some(&Value::Bool(false)),
        "{}",
        answer.body
    );
}

#[test]
fn g1_14_the_map_budget_bounds_the_reply() {
    let server = Server::start("budget", &[]);
    let answer = server.call("POST", &server.path("map"), r#"{"budget":800}"#);
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert!(answer.body.len() < 200_000, "the reply is bounded");
    assert!(answer.body.contains("\"schema\":1"), "{}", answer.body);
    let zero = server.call("POST", &server.path("map"), r#"{"budget":0}"#);
    assert_eq!(zero.status, 400, "{}", zero.body);
}

#[test]
fn g1_15_a_qualified_name_round_trips() {
    let server = Server::start("qualified", &[]);
    let name = find_name(&server, "doubled");
    assert!(name.contains("::"), "{name}");
    let target = server.path(&format!("symbols/{}", encode(&name)));
    let answer = server.get(&target);
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(
        answer.body.trim(),
        server.cli(&["show", &name]).trim(),
        "the same envelope on both surfaces"
    );
}

#[test]
fn g1_16_the_server_opens_no_outbound_socket() {
    let server = Server::start("inert", &[]);
    let pid = server.child.id().to_string();
    let output = Command::new("lsof")
        .args(["-a", "-p", &pid, "-i", "TCP"])
        .output();
    match output {
        Ok(output) => {
            assert!(
                output.stdout.is_empty(),
                "the server holds a TCP socket: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
        // A host without lsof cannot answer this probe; the inertness
        // suite in the release battery covers the same ground.
        Err(_) => return,
    }
    assert_eq!(server.get("/v1/health").status, 200);
}

/// Runs each case on both surfaces and compares the bodies byte for byte.
fn assert_parity(server: &Server, cases: &[(Vec<&str>, &str, &str, &str)], doubled: &str) {
    for (args, method, rest, body) in cases {
        let target = server.path(&rest.replace("%PLACEHOLDER%", &encode(doubled)));
        let answer = server.call(method, &target, body);
        let cli = server.cli(args);
        assert_eq!(
            answer.body.trim(),
            cli.trim(),
            "{method} {target} differs from `{}`",
            args.join(" ")
        );
    }
}

#[test]
fn every_symbol_route_answers_the_command_lines_envelope() {
    let server = Server::start("psym", &[]);
    let doubled = find_name(&server, "doubled");
    let cases: Vec<(Vec<&str>, &str, &str, &str)> = vec![
        (vec!["status"], "GET", "status", ""),
        (vec!["find", "Square"], "GET", "symbols?q=Square", ""),
        (
            vec!["show", doubled.as_str()],
            "GET",
            "symbols/%PLACEHOLDER%",
            "",
        ),
        (vec!["callers", "area"], "GET", "symbols/area/callers", ""),
        (
            vec!["callees", "crate::run"],
            "GET",
            "symbols/crate%3A%3Arun/callees",
            "",
        ),
    ];
    assert_parity(&server, &cases, &doubled);
}

#[test]
fn every_view_route_answers_the_command_lines_envelope() {
    let server = Server::start("pview", &[]);
    let doubled = find_name(&server, "doubled");
    let cases: Vec<(Vec<&str>, &str, &str, &str)> = vec![
        (
            vec!["impact", "one"],
            "POST",
            "impact",
            r#"{"symbol":"one"}"#,
        ),
        (vec!["cycles"], "GET", "cycles", ""),
        (vec!["rank"], "GET", "rank", ""),
        (vec!["graph"], "GET", "graph", ""),
        (
            vec!["map", "--budget", "800"],
            "POST",
            "map",
            r#"{"budget":800}"#,
        ),
    ];
    assert_parity(&server, &cases, &doubled);
}

#[test]
fn every_file_route_answers_the_command_lines_envelope() {
    let server = Server::start("pfile", &[]);
    let doubled = find_name(&server, "doubled");
    let cases: Vec<(Vec<&str>, &str, &str, &str)> = vec![
        (
            vec!["cochange", "engine/src/lib.rs"],
            "GET",
            "cochange/engine/src/lib.rs",
            "",
        ),
        (
            vec!["path", "one", "three"],
            "GET",
            "path?from=one&to=three",
            "",
        ),
        (
            vec!["facts", "--kind", "summary"],
            "POST",
            "facts",
            r#"{"kind":"summary"}"#,
        ),
        (vec!["order", "--diff"], "POST", "order", "{}"),
    ];
    assert_parity(&server, &cases, &doubled);
}

#[test]
fn the_keyless_routes_answer_the_command_lines_envelope() {
    let server = Server::start("pkey", &[]);
    let repos = server.get("/v1/repos");
    assert_eq!(repos.body.trim(), server.cli_plain(&["repos"]).trim());
    let version = server.get("/v1/version");
    assert_eq!(version.body.trim(), server.cli_plain(&["version"]).trim());
    let health = server.get("/v1/health");
    assert_eq!(health.body.trim(), server.cli_plain(&["doctor"]).trim());
    assert_eq!(health.status, 200);
}

#[test]
fn the_openapi_route_prints_the_checked_in_document() {
    let server = Server::start("openapi", &[]);
    let answer = server.get("/v1/openapi");
    assert_eq!(answer.status, 200);
    assert_eq!(answer.header("content-type"), Some("application/json"));
    let document: Value = answer.json();
    assert_eq!(
        at(&document, "/openapi").and_then(Value::as_str),
        Some("3.1.0")
    );
    assert_eq!(
        answer.body.trim(),
        server.cli_plain(&["openapi"]).trim(),
        "the route and the command line print one document"
    );
}

#[test]
fn index_and_remove_are_gated_and_work_with_the_flag() {
    let server = Server::start("writes", &["--allow-index"]);
    let indexed = server.call("POST", &server.path("index"), "");
    assert_eq!(indexed.status, 200, "{}", indexed.body);
    assert!(indexed.body.contains("\"ok\":true"), "{}", indexed.body);
    let removed = server.call("DELETE", &format!("/v1/repos/{}", server.key), "");
    assert_eq!(removed.status, 200, "{}", removed.body);
    assert!(removed.body.contains("\"ok\":true"), "{}", removed.body);
    let repos: Value = server.get("/v1/repos").json();
    assert_eq!(
        at(&repos, "/data/repos")
            .and_then(Value::as_array)
            .expect("repos")
            .len(),
        0
    );
}

#[test]
fn edit_and_checkpoint_routes_preview_with_the_flag() {
    let server = Server::start("edits", &["--allow-edit"]);
    let preview = server.call(
        "POST",
        &server.path("edits"),
        r#"{"op":"replace","symbol":"one","body":"pub fn one() -> u32 { 7 }","dry_run":true}"#,
    );
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert!(preview.body.contains("\"ok\":true"), "{}", preview.body);
    let list = server.get(&server.path("checkpoints"));
    assert_eq!(list.status, 200, "{}", list.body);
    assert!(list.body.contains("\"ok\":true"), "{}", list.body);
    let unknown_op = server.call(
        "POST",
        &server.path("edits"),
        r#"{"op":"explode","symbol":"one"}"#,
    );
    assert_eq!(unknown_op.status, 400, "{}", unknown_op.body);
    let without_op = server.call("POST", &server.path("edits"), r#"{"symbol":"one"}"#);
    assert_eq!(without_op.status, 400, "{}", without_op.body);
}

#[test]
fn a_method_on_a_known_path_is_405_with_allow() {
    let server = Server::start("methods", &[]);
    let answer = server.call("PUT", "/v1/health", "");
    assert_eq!(answer.status, 405, "{}", answer.body);
    assert_eq!(answer.header("allow"), Some("GET"));
    let unknown = server.get("/v1/nothing");
    assert_eq!(unknown.status, 404, "{}", unknown.body);
    let trace = server.call("TRACE", "/v1/health", "");
    assert_eq!(trace.status, 405, "{}", trace.body);
}

#[test]
fn head_is_a_get_without_the_body() {
    let server = Server::start("head", &[]);
    let get = server.get("/v1/version");
    let head = server.call("HEAD", "/v1/version", "");
    assert_eq!(head.status, 200);
    assert_eq!(head.body, "");
    assert_eq!(
        head.header("content-length"),
        Some(get.body.len().to_string().as_str())
    );
}
