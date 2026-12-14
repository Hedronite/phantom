//! The listeners: a Unix socket by default, loopback TCP on request.
//!
//! The socket is the authentication: the run directory is `0700` and the
//! socket file `0600`, so only this user can connect. Before binding, a
//! live socket at the same path is a refusal (`LockHeld`, not a second
//! server) and a dead one is unlinked; the encoded path is checked against
//! the platform's `sun_path` limit first.
//!
//! A loopback listener writes (or reads) `run/token`, 32 random bytes in
//! hex with mode `0600`, and every request must carry it. There is no
//! host flag at all: the bind address is `127.0.0.1` by construction, so a
//! non-loopback listener cannot be started here.
//!
//! Connections are worked by a fixed pool of [`http::WORKERS`] threads fed
//! by an accept loop, each with a read and a write timeout, one request per
//! connection.

use std::fs::Permissions;
use std::io::{BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use phantom_fractal_proto::ErrorKind;

use super::config::{self, ServeOptions};
use super::http;
use super::route;
use crate::ops::Failure;

/// The longest `sun_path` the platforms Phantom builds for accept, in
/// bytes, including the terminating NUL; macOS is the smaller.
const SUN_PATH_MAX: usize = 104;

/// Serves until the process is killed, or reports why it cannot start.
pub(crate) fn run(options: &ServeOptions) -> Result<(), Failure> {
    if let Some(data) = &options.data_dir {
        phantom_fractal_store::set_data_root(data);
    }
    let run_dir = config::run_dir(options.data_dir.as_deref());
    create_dir(&run_dir)?;
    match options.port {
        Some(port) => {
            // The bind comes first: a refused port must not leave a token.
            let listener = bind_loopback(port)?;
            let token = token(&run_dir)?;
            serve(&Listening::Tcp(listener), options, Some(&token))
        }
        None => {
            let socket = config::socket_path(options, &run_dir);
            let listener = bind_socket(&socket)?;
            serve(&Listening::Unix(listener), options, None)
        }
    }
}

/// Creates `path` with mode `0700`. An existing directory keeps its mode.
fn create_dir(path: &Path) -> Result<(), Failure> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
        .create(path)
        .map_err(|_| Failure::new(ErrorKind::Usage, "the run directory could not be created"))
}

/// Binds `path`, refusing a live socket and clearing a dead one.
fn bind_socket(path: &Path) -> Result<UnixListener, Failure> {
    use std::os::unix::ffi::OsStrExt;

    if path.as_os_str().as_bytes().len() + 1 > SUN_PATH_MAX {
        return Err(Failure::new(
            ErrorKind::Usage,
            "the socket path is longer than the platform allows; pass --socket with a shorter one",
        ));
    }
    if let Some(parent) = path.parent() {
        create_dir(parent)?;
    }
    if path.exists() {
        if UnixStream::connect(path).is_ok() {
            return Err(Failure::new(
                ErrorKind::LockHeld,
                "another server is listening on this socket",
            ));
        }
        std::fs::remove_file(path)
            .map_err(|_| Failure::new(ErrorKind::Usage, "the dead socket could not be removed"))?;
    }
    let listener = UnixListener::bind(path)
        .map_err(|_| Failure::new(ErrorKind::Usage, "the socket could not be bound"))?;
    std::fs::set_permissions(path, Permissions::from_mode(0o600))
        .map_err(|_| Failure::new(ErrorKind::Usage, "the socket mode could not be set"))?;
    Ok(listener)
}

/// Binds `127.0.0.1:port`, refusing the wildcard port.
fn bind_loopback(port: u16) -> Result<TcpListener, Failure> {
    if port == 0 {
        return Err(Failure::new(
            ErrorKind::Usage,
            "--port needs a fixed port; 0 picks one this server never names",
        ));
    }
    TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .map_err(|_| Failure::new(ErrorKind::Usage, "the loopback port could not be bound"))
}

/// The bearer token: the existing one, or a new one written `0600`.
fn token(run_dir: &Path) -> Result<String, Failure> {
    let path = config::token_path(run_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        // Missing or unreadable: make one. `create_token` never overwrites
        // a file that appeared meanwhile, and its own guards say which
        // failure it was.
        Err(_) => return create_token(&path),
    };
    check(text.trim())
}

/// A token is 64 hexadecimal characters; anything else is refused, not
/// replaced, so a damaged file is visible rather than silently rotated.
fn check(text: &str) -> Result<String, Failure> {
    if text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(text.to_ascii_lowercase())
    } else {
        Err(Failure::new(
            ErrorKind::Usage,
            "the token file does not hold 32 bytes of hex",
        ))
    }
}

/// Writes a fresh token, `0600`, and never over an existing file.
fn create_token(path: &Path) -> Result<String, Failure> {
    let token = random_token()?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    match options.open(path) {
        Ok(mut file) => file
            .write_all(token.as_bytes())
            .map(|()| token)
            .map_err(|_| Failure::new(ErrorKind::Usage, "the token file could not be written")),
        // Another process won the race; its token is the one on disk.
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let text = std::fs::read_to_string(path)
                .map_err(|_| Failure::new(ErrorKind::Usage, "the token file could not be read"))?;
            check(text.trim())
        }
        Err(_) => Err(Failure::new(
            ErrorKind::Usage,
            "the token file could not be created",
        )),
    }
}

/// 32 bytes from the kernel's entropy source, as lowercase hex.
fn random_token() -> Result<String, Failure> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|_| Failure::new(ErrorKind::Usage, "there is no entropy source for the token"))?;
    Ok(hex(&bytes))
}

/// Lowercase hexadecimal.
fn hex(bytes: &[u8]) -> String {
    /// One hexadecimal digit, without a lookup table to index.
    fn digit(nibble: u8) -> char {
        if nibble < 10 {
            char::from(b'0' + nibble)
        } else {
            char::from(b'a' + nibble - 10)
        }
    }
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(digit(*byte >> 4));
        out.push(digit(*byte & 0x0f));
    }
    out
}

/// One bound listener.
enum Listening {
    /// A Unix domain socket.
    Unix(UnixListener),
    /// A loopback TCP socket.
    Tcp(TcpListener),
}

impl Listening {
    /// The next connection.
    fn accept(&self) -> std::io::Result<Stream> {
        match self {
            Self::Unix(listener) => listener
                .accept()
                .map(|(stream, _address)| Stream::Unix(stream)),
            Self::Tcp(listener) => listener
                .accept()
                .map(|(stream, _address)| Stream::Tcp(stream)),
        }
    }
}

/// One accepted connection, either transport.
enum Stream {
    /// A Unix domain connection.
    Unix(UnixStream),
    /// A loopback TCP connection.
    Tcp(TcpStream),
}

impl Stream {
    /// The read and write timeouts that bound a slow client.
    fn set_timeouts(&self, limit: std::time::Duration) -> std::io::Result<()> {
        match self {
            Self::Unix(stream) => {
                stream.set_read_timeout(Some(limit))?;
                stream.set_write_timeout(Some(limit))
            }
            Self::Tcp(stream) => {
                stream.set_read_timeout(Some(limit))?;
                stream.set_write_timeout(Some(limit))
            }
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(stream) => stream.read(buf),
            Self::Tcp(stream) => stream.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(stream) => stream.write(buf),
            Self::Tcp(stream) => stream.write(buf),
        }
    }

    /// Both transports write straight through: `UnixStream::flush` and
    /// `TcpStream::flush` are documented as no-ops, so this is one too.
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The accept loop: hand each connection to the pool, until the process
/// ends.
fn serve(
    listening: &Listening,
    options: &ServeOptions,
    token: Option<&str>,
) -> Result<(), Failure> {
    accept_loop(listening, options, token, usize::MAX)
}

/// [`serve`] with a bound on how many connections it hands over. A server
/// passes [`usize::MAX`]; a unit test passes one so the loop returns and its
/// work is measured rather than lost with the killed process.
fn accept_loop(
    listening: &Listening,
    options: &ServeOptions,
    token: Option<&str>,
    limit: usize,
) -> Result<(), Failure> {
    let (sender, receiver) = mpsc::channel::<Stream>();
    let receiver = Arc::new(Mutex::new(receiver));
    for _ in 0..http::WORKERS {
        let receiver = Arc::clone(&receiver);
        let options = options.clone();
        let token = token.map(str::to_owned);
        std::thread::spawn(move || worker(&receiver, &options, token.as_deref()));
    }
    for _ in 0..limit {
        match listening.accept() {
            Ok(stream) => {
                // A peer that closed before `accept` makes macOS refuse
                // the timeout socket options (EINVAL); that connection is
                // already at EOF, so the timeouts are best effort and the
                // stream still goes to a worker to be read and closed.
                drop(stream.set_timeouts(http::TIMEOUT));
                if sender.send(stream).is_err() {
                    return Ok(());
                }
            }
            // A failed accept is transient here (a peer that vanished);
            // the pause keeps a persistent one from spinning.
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    Ok(())
}

/// One worker: take a connection, answer one request, close it.
fn worker(receiver: &Mutex<mpsc::Receiver<Stream>>, options: &ServeOptions, token: Option<&str>) {
    loop {
        let stream = match receiver.lock() {
            Ok(guard) => guard.recv(),
            Err(_) => return,
        };
        let Ok(mut stream) = stream else {
            return;
        };
        drop(handle(&mut stream, options, token));
    }
}

/// One request on one connection.
fn handle(stream: &mut Stream, options: &ServeOptions, token: Option<&str>) -> std::io::Result<()> {
    let (response, body) = {
        let mut reader = BufReader::new(&mut *stream);
        route::answer(&mut reader, options, token)
    };
    response.write_to(stream, body)
}

#[cfg(test)]
mod tests {
    use std::io::BufRead;
    use std::os::unix::ffi::OsStrExt;

    /// A short scratch root: a socket path must fit the platform's
    /// `sun_path`, and the system temp directory can be long enough to use
    /// that up.
    fn scratch_root() -> std::path::PathBuf {
        std::path::PathBuf::from("/tmp")
    }

    use super::*;

    #[test]
    fn a_token_is_thirty_two_bytes_of_hex() {
        let token = random_token().expect("entropy");
        assert_eq!(token.len(), 64, "{token}");
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(token, random_token().expect("entropy"), "not a constant");
        assert_eq!(hex(&[0x00, 0x0f, 0xab]), "000fab");
    }

    #[test]
    fn a_stored_token_is_checked_not_rotated() {
        let good = "a".repeat(64);
        assert_eq!(check(&good).expect("valid"), good);
        assert_eq!(check(&good.to_uppercase()).expect("valid"), good);
        assert!(check("a").is_err(), "short");
        assert!(check(&("z".repeat(64))).is_err(), "not hex");
    }

    #[test]
    fn a_token_file_is_written_once_with_mode_0600() {
        let dir = scratch_root().join(format!("phantom-token-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("token");
        let first = create_token(&path).expect("writes");
        assert_eq!(first.len(), 64);
        let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(token(&dir).expect("reads"), first, "the same token");
        std::fs::write(&path, "broken").expect("overwrite");
        assert!(
            token(&dir).is_err(),
            "a damaged file is refused, not replaced"
        );
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn the_run_directory_is_private() {
        let dir = scratch_root().join(format!("phantom-run-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let inner = dir.join("run");
        create_dir(&inner).expect("creates");
        let mode = std::fs::metadata(&inner)
            .expect("stat")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        create_dir(&inner).expect("an existing directory is fine");
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn the_wildcard_port_is_refused_and_a_loopback_one_binds() {
        assert!(bind_loopback(0).is_err(), "0 is refused");
        let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("probe");
        let port = probe.local_addr().expect("addr").port();
        drop(probe);
        let listener = bind_loopback(port).expect("binds");
        let address = listener.local_addr().expect("addr");
        assert_eq!(address.ip(), Ipv4Addr::LOCALHOST);
    }

    #[test]
    fn a_socket_path_over_the_platform_limit_is_refused() {
        let long = scratch_root().join("a".repeat(SUN_PATH_MAX + 8));
        let failure = bind_socket(&long).expect_err("too long");
        assert_eq!(failure.kind(), ErrorKind::Usage);
        assert!(
            failure
                .message()
                .contains("longer than the platform allows"),
            "{failure:?}"
        );
    }

    #[test]
    fn a_live_socket_is_a_refusal_and_a_dead_one_is_cleared() {
        let dir = scratch_root().join(format!("phantom-sock-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("api.sock");
        let live = bind_socket(&path).expect("binds");
        let failure = bind_socket(&path).expect_err("refused while live");
        assert_eq!(failure.kind(), ErrorKind::LockHeld);
        drop(live);
        assert!(path.exists(), "the socket file stays after the listener");
        let again = bind_socket(&path).expect("clears the dead socket");
        drop(again);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn the_accept_loop_answers_one_connection() {
        let dir = scratch_root().join(format!("phantom-accept-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("s");
        let listener = UnixListener::bind(&path).expect("binds");
        let socket = path;
        let client = std::thread::spawn(move || {
            let stream = UnixStream::connect(&socket).expect("connect");
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(120)))
                .expect("timeout");
            let mut stream = stream;
            stream
                .write_all(b"GET /v1/health HTTP/1.1\r\nhost: x\r\n\r\n")
                .expect("write");
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).expect("status");
            let mut body = String::new();
            reader.read_to_string(&mut body).expect("body");
            (line, body)
        });
        let options = ServeOptions::default();
        accept_loop(&Listening::Unix(listener), &options, None, 1).expect("one accept");
        let (line, body) = client.join().expect("client");
        assert!(line.contains(" 200 "), "{line}");
        assert!(body.contains("\"schema\":1"), "{body}");
        // The sender is gone with the loop, so the workers end here.
        std::thread::sleep(std::time::Duration::from_millis(50));
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn the_tcp_transport_reads_writes_and_flushes() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("probe");
        let port = listener.local_addr().expect("addr").port();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
            stream.write_all(b"ping").expect("write");
            let mut buffer = [0u8; 4];
            stream.read_exact(&mut buffer).expect("read");
            buffer
        });
        let (accepted, _) = listener.accept().expect("accepts");
        let mut stream = Stream::Tcp(accepted);
        assert!(stream.set_timeouts(http::TIMEOUT).is_ok());
        let mut buffer = [0u8; 4];
        stream.read_exact(&mut buffer).expect("read");
        assert_eq!(&buffer, b"ping");
        stream.write_all(b"pong").expect("write");
        stream.flush().expect("flush");
        assert_eq!(&client.join().expect("client"), b"pong");
        let listening = Listening::Tcp(listener);
        let client = std::thread::spawn(move || {
            drop(TcpStream::connect(("127.0.0.1", port)));
        });
        let accepted = listening.accept().expect("accepts");
        assert!(matches!(accepted, Stream::Tcp(_)));
        drop(client);
    }

    #[test]
    fn a_missing_token_is_created_and_an_unreadable_one_is_refused() {
        let dir = scratch_root().join(format!("phantom-token-missing-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("dir");
        let created = token(&dir).expect("creates one");
        assert_eq!(created.len(), 64);
        assert_eq!(token(&dir).expect("reads it"), created);
        std::fs::remove_file(dir.join("token")).expect("remove");
        std::fs::create_dir(dir.join("token")).expect("a directory in place of the file");
        let failure = token(&dir).expect_err("a directory is not a token");
        // A read that failed is reported as a read, not as a missing file
        // that a fresh token would fix.
        let reported = format!("{failure:?}");
        assert!(
            reported.contains("the token file could not be read"),
            "{reported}"
        );
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn a_token_race_reads_the_winner_and_a_bad_place_is_refused() {
        let dir = scratch_root().join(format!("phantom-token-race-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("token");
        let winner = "b".repeat(64);
        std::fs::write(&path, &winner).expect("write");
        assert_eq!(create_token(&path).expect("reads the winner"), winner);
        let nowhere = dir.join("no").join("such").join("token");
        let failure = create_token(&nowhere).expect_err("no directory to write in");
        assert_eq!(
            failure.message(),
            "the token file could not be created",
            "{failure:?}"
        );
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn a_directory_at_the_socket_path_is_cleared_and_a_run_directory_that_cannot_be_made_is_refused()
     {
        let dir = scratch_root().join(format!("phantom-sock-dir-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("api.sock");
        std::fs::create_dir(&path).expect("a directory in place of the socket");
        assert!(
            bind_socket(&path).is_err(),
            "the directory cannot be unlinked"
        );
        let file = dir.join("file");
        std::fs::write(&file, b"x").expect("write");
        assert!(
            create_dir(&file.join("below")).is_err(),
            "a file is not a directory"
        );
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn the_timeout_bounds_a_silent_peer() {
        let (client, server) = UnixStream::pair().expect("pair");
        let mut stream = Stream::Unix(server);
        stream
            .set_timeouts(std::time::Duration::from_millis(100))
            .expect("timeouts");
        let (sender, receiver) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut buffer = [0u8; 1];
            let outcome = stream.read(&mut buffer).map_err(|error| error.kind());
            let _sent = sender.send(outcome);
        });
        let outcome = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the read ended");
        assert_eq!(
            outcome,
            Err(std::io::ErrorKind::WouldBlock),
            "a silent peer is a timeout, not a block"
        );
        drop(client);
        reader.join().expect("the reader");
    }

    #[test]
    fn the_socket_path_limit_is_exact() {
        let base = scratch_root().join(format!("phantom-path-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&base));
        std::fs::create_dir_all(&base).expect("dir");
        // The encoded path plus its NUL must fit in SUN_PATH_MAX.
        let prefix = base.as_os_str().as_bytes().len() + 1;
        let padded = |total: usize| base.join("a".repeat(total - prefix));
        let fits = padded(SUN_PATH_MAX - 1);
        assert!(
            bind_socket(&fits).is_ok(),
            "a path one byte under the limit binds"
        );
        drop(std::fs::remove_file(&fits));
        let refuses = padded(SUN_PATH_MAX);
        let failure = bind_socket(&refuses).expect_err("too long");
        assert!(
            failure
                .message()
                .contains("longer than the platform allows"),
            "the check, not the kernel, refuses it: {failure:?}"
        );
        drop(std::fs::remove_dir_all(&base));
    }
}
