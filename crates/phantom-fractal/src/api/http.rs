//! HTTP/1.1 framing: one bounded request in, one bounded response out.
//!
//! Hard caps come before allocation, so a hostile peer cannot make the
//! server grow a buffer it did not agree to: the request line is 8 KiB and
//! the method 8 bytes, the target 2 KiB, at most 64 header lines of 8 KiB
//! each, and a body of at most 1 MiB. Framing is `Content-Length` or
//! nothing: `Transfer-Encoding` and `Expect` are refused outright rather
//! than parsed, and a repeated `Content-Length` is a malformed request.
//!
//! Every response says `Connection: close` and is the last thing on its
//! connection, which is why there is no keep-alive, no pipelining and no
//! chunked encoder here.

use std::io::{BufRead, Write};
use std::time::Duration;

use phantom_fractal_proto::ErrorKind;

use crate::ops::{self, Failure};

/// The most one request line or header line may hold, in bytes.
pub(crate) const MAX_LINE: usize = 8 * 1024;
/// The longest method the server names; anything longer is malformed.
pub(crate) const MAX_METHOD: usize = 8;
/// The longest request target, in bytes.
pub(crate) const MAX_TARGET: usize = 2 * 1024;
/// The most header lines one request may carry.
pub(crate) const MAX_HEADERS: usize = 64;
/// The largest body the server reads, in bytes.
pub(crate) const MAX_BODY: usize = 1024 * 1024;
/// How long a read or a write on one connection may take.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(5);
/// The connections worked at once; the accept thread is separate.
pub(crate) const WORKERS: usize = 4;

/// The methods the router answers. Anything else is `405`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Method {
    /// `GET`.
    Get,
    /// `HEAD`, answered like `GET` without the body.
    Head,
    /// `POST`.
    Post,
    /// `DELETE`.
    Delete,
    /// Any other token; the router answers `405`.
    Other,
}

impl Method {
    /// The method `name` spells, or [`Method::Other`].
    pub(crate) fn parse(name: &str) -> Self {
        match name {
            "GET" => Self::Get,
            "HEAD" => Self::Head,
            "POST" => Self::Post,
            "DELETE" => Self::Delete,
            _ => Self::Other,
        }
    }

    /// The token this method is written as.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Delete => "DELETE",
            Self::Other => "OTHER",
        }
    }
}

/// One parsed request. The body is already read and bounded.
#[derive(Debug)]
pub(crate) struct Request {
    /// The method, as parsed.
    pub(crate) method: Method,
    /// The raw target, still percent-encoded.
    pub(crate) target: String,
    /// Header names lower-cased, values trimmed.
    pub(crate) headers: Vec<(String, String)>,
    /// The body, at most [`MAX_BODY`] bytes.
    pub(crate) body: Vec<u8>,
}

impl Request {
    /// The first value of header `name`, lower-cased on both sides.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(seen, _)| seen == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Whether a response carries its body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Body {
    /// The whole response.
    Full,
    /// The head only, for `HEAD`.
    Head,
}

/// One response: a status, the envelope, and any extra header.
#[derive(Debug)]
pub(crate) struct Response {
    /// The status code.
    pub(crate) status: u16,
    /// The body, always one JSON document.
    pub(crate) body: String,
    /// Extra headers, written after the fixed ones.
    pub(crate) extra: Vec<(&'static str, String)>,
}

impl Response {
    /// `status` with a JSON `body`.
    pub(crate) fn new(status: u16, body: String) -> Self {
        Self {
            status,
            body,
            extra: Vec::new(),
        }
    }

    /// `200` with a JSON `body`.
    pub(crate) fn ok(body: String) -> Self {
        Self::new(200, body)
    }

    /// The response one failure is: its kind's status and its envelope.
    pub(crate) fn failure(failure: Failure) -> Self {
        let status = status_for(failure.kind());
        let (json, _exit) = ops::envelope::<()>(Err(failure));
        Self::new(status, json.unwrap_or_else(|_| "null".to_owned()))
    }

    /// This response with another status, keeping its envelope.
    pub(crate) fn with_status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    /// This response plus one header.
    pub(crate) fn with_header(mut self, name: &'static str, value: String) -> Self {
        self.extra.push((name, value));
        self
    }

    /// Writes the response, with or without its body.
    pub(crate) fn write_to(&self, stream: &mut impl Write, body: Body) -> std::io::Result<()> {
        let mut head = format!(
            "HTTP/1.1 {} {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close",
            self.status,
            reason(self.status),
            self.body.len()
        );
        for (name, value) in &self.extra {
            head.push_str("\r\n");
            head.push_str(name);
            head.push_str(": ");
            head.push_str(value);
        }
        head.push_str("\r\n\r\n");
        stream.write_all(head.as_bytes())?;
        if body == Body::Full {
            stream.write_all(self.body.as_bytes())?;
        }
        stream.flush()
    }
}

/// Reads one request, or answers the framing error that stops it.
pub(crate) fn read(reader: &mut impl BufRead) -> Result<Request, Response> {
    let line = line(reader, MAX_LINE, 400)?
        .ok_or_else(|| malformed("the connection closed before a request line"))?;
    let (method, target, _version) = request_line(&line)?;
    let headers = headers(reader)?;
    let length = length(&headers)?;
    let body = body(reader, length)?;
    Ok(Request {
        method: Method::parse(method),
        target: target.to_owned(),
        headers,
        body,
    })
}

/// The three parts of the request line.
fn request_line(line: &str) -> Result<(&str, &str, &str), Response> {
    let mut parts = line.splitn(4, ' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(malformed("the request line is not METHOD TARGET VERSION"));
    };
    if method.is_empty() || method.len() > MAX_METHOD {
        return Err(malformed("the method is empty or longer than 8 bytes"));
    }
    if target.is_empty() || target.len() > MAX_TARGET {
        return Err(malformed("the target is empty or longer than 2 KiB"));
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(malformed(
            "the request line names no supported HTTP version",
        ));
    }
    Ok((method, target, version))
}

/// The headers, lower-cased, capped in count and line length.
fn headers(reader: &mut impl BufRead) -> Result<Vec<(String, String)>, Response> {
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let Some(line) = line(reader, MAX_LINE, 431)? else {
            return Err(malformed("the headers ended before a blank line"));
        };
        if line.is_empty() {
            return Ok(headers);
        }
        if headers.len() == MAX_HEADERS {
            return Err(status(431, "the request carries more than 64 headers"));
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(malformed("a header line has no colon"));
        };
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() || name.contains(' ') {
            return Err(malformed("a header name is empty or holds a space"));
        }
        headers.push((name, value.trim().to_owned()));
    }
}

/// The `Content-Length` the headers name, after refusing every other
/// framing.
fn length(headers: &[(String, String)]) -> Result<usize, Response> {
    let mut length = None;
    for (name, value) in headers {
        match name.as_str() {
            "transfer-encoding" => {
                return Err(status(
                    400,
                    "transfer-encoding is refused; send content-length",
                ));
            }
            "expect" => return Err(status(501, "expect is not implemented")),
            "content-length" => {
                if length.is_some() {
                    return Err(malformed("content-length is repeated"));
                }
                length = Some(parse_length(value)?);
            }
            _ => {}
        }
    }
    Ok(length.unwrap_or(0))
}

/// One `Content-Length` value, capped.
fn parse_length(value: &str) -> Result<usize, Response> {
    let length: usize = value
        .parse()
        .map_err(|_| malformed("content-length is not a number"))?;
    if length > MAX_BODY {
        return Err(status(413, "the body is larger than 1 MiB"));
    }
    Ok(length)
}

/// Exactly `length` body bytes.
fn body(reader: &mut impl BufRead, length: usize) -> Result<Vec<u8>, Response> {
    let mut body = vec![0; length];
    reader
        .read_exact(&mut body)
        .map_err(|_| malformed("the body ended before content-length bytes"))?;
    Ok(body)
}

/// One CRLF-terminated line without its terminator, or `None` at EOF
/// before any byte. A line that reaches `cap` bytes is refused with
/// `status`.
fn line(reader: &mut impl BufRead, cap: usize, overflow: u16) -> Result<Option<String>, Response> {
    let mut bytes = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        match reader.read(&mut byte) {
            Ok(0) => return eof(&bytes),
            Ok(_) => {}
            Err(_) => return Err(malformed("the connection could not be read")),
        }
        if byte[0] == b'\n' {
            return finish(bytes);
        }
        if bytes.len() == cap {
            return Err(status(overflow, "a line is longer than the cap"));
        }
        bytes.push(byte[0]);
    }
}

/// A stream that ended before a newline: nothing at all is `None`, and any
/// bytes are a cut line.
fn eof(bytes: &[u8]) -> Result<Option<String>, Response> {
    if bytes.is_empty() {
        Ok(None)
    } else {
        Err(malformed("a line ended without a newline"))
    }
}

/// One line's bytes, with its CRLF stripped.
fn finish(mut bytes: Vec<u8>) -> Result<Option<String>, Response> {
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| malformed("a line is not UTF-8"))
}

/// The status one envelope failure kind answers with.
pub(crate) fn status_for(kind: ErrorKind) -> u16 {
    match kind {
        ErrorKind::Ok => 200,
        ErrorKind::Usage => 400,
        ErrorKind::NoIndex => 409,
        ErrorKind::NotFound => 404,
        ErrorKind::LockHeld => 423,
        ErrorKind::SchemaNewer => 412,
        ErrorKind::Ambiguous => 409,
    }
}

/// The reason phrase for each status the server writes.
const REASONS: &[(u16, &str)] = &[
    (200, "OK"),
    (400, "Bad Request"),
    (401, "Unauthorized"),
    (403, "Forbidden"),
    (404, "Not Found"),
    (405, "Method Not Allowed"),
    (412, "Precondition Failed"),
    (413, "Content Too Large"),
    (423, "Locked"),
    (431, "Request Header Fields Too Large"),
    (501, "Not Implemented"),
    (505, "HTTP Version Not Supported"),
];

/// The reason phrase for `status`. Unknown codes still read as a status.
fn reason(status: u16) -> &'static str {
    REASONS
        .iter()
        .find(|(code, _)| *code == status)
        .map_or("Error", |(_, phrase)| phrase)
}

/// The response for a malformed request.
fn malformed(message: &str) -> Response {
    refuse(400, message)
}

/// The response for a framing error with its own status.
fn status(code: u16, message: &str) -> Response {
    refuse(code, message)
}

/// A usage failure as a response with `code`.
fn refuse(code: u16, message: &str) -> Response {
    Response::failure(Failure::new(ErrorKind::Usage, message)).with_status(code)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// One field of a JSON value, without indexing.
    fn field<'a>(value: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
        value.get(name)
    }

    fn request(text: &str) -> Result<Request, Response> {
        read(&mut Cursor::new(text.as_bytes()))
    }

    #[test]
    fn the_caps_are_the_documented_numbers() {
        assert_eq!(MAX_LINE, 8192);
        assert_eq!(MAX_METHOD, 8);
        assert_eq!(MAX_TARGET, 2048);
        assert_eq!(MAX_HEADERS, 64);
        assert_eq!(MAX_BODY, 1_048_576);
        assert_eq!(TIMEOUT, Duration::from_secs(5));
        assert_eq!(WORKERS, 4);
    }

    #[test]
    fn a_method_is_one_of_four_and_never_panics() {
        for (text, expected) in [
            ("GET", Method::Get),
            ("HEAD", Method::Head),
            ("POST", Method::Post),
            ("DELETE", Method::Delete),
            ("PUT", Method::Other),
            ("get", Method::Other),
        ] {
            assert_eq!(Method::parse(text), expected, "{text}");
        }
        assert_eq!(Method::Get.name(), "GET");
        assert_eq!(Method::Head.name(), "HEAD");
        assert_eq!(Method::Post.name(), "POST");
        assert_eq!(Method::Delete.name(), "DELETE");
        assert_eq!(Method::Other.name(), "OTHER");
    }

    #[test]
    fn a_well_formed_request_is_read_with_its_body() {
        let parsed = request("POST /a/b HTTP/1.1\r\nContent-Length: 3\r\nX-Thing:  v \r\n\r\nabc")
            .expect("parses");
        assert_eq!(parsed.method, Method::Post);
        assert_eq!(parsed.target, "/a/b");
        assert_eq!(parsed.body, b"abc");
        assert_eq!(parsed.header("x-thing"), Some("v"));
        assert_eq!(parsed.header("absent"), None);
    }

    #[test]
    fn a_request_line_is_three_parts_and_a_supported_version() {
        for text in [
            "GET / HTTP/1.1 extra\r\n\r\n",
            "GET / HTTP/2\r\n\r\n",
            "GET  HTTP/1.1\r\n\r\n",
            "\r\n\r\n",
            "GET / HTTP/1.1\r\n",
        ] {
            assert!(request(text).is_err(), "{text:?}");
        }
        assert!(request("GET  / HTTP/1.1\r\n\r\n").is_err(), "empty target");
        assert!(
            request("GET / HTTP/1.0\r\n\r\n").is_ok(),
            "HTTP/1.0 is framed the same"
        );
    }

    #[test]
    fn the_caps_hold_at_the_boundary() {
        let method = "M".repeat(MAX_METHOD + 1);
        assert!(request(&format!("{method} / HTTP/1.1\r\n\r\n")).is_err());
        let target = format!("/{}", "a".repeat(MAX_TARGET));
        assert!(request(&format!("GET {target} HTTP/1.1\r\n\r\n")).is_err());
        let mut headers = String::new();
        for index in 0..=MAX_HEADERS {
            headers.push_str(&format!("x-{index}: y\r\n"));
        }
        assert!(request(&format!("GET / HTTP/1.1\r\n{headers}\r\n")).is_err());
        let exact = format!("GET / HTTP/1.1\r\ncontent-length: {}\r\n\r\n", MAX_BODY + 1);
        assert_eq!(
            request(&exact).expect_err("too large").status,
            413,
            "the body cap"
        );
    }

    #[test]
    fn a_header_without_a_colon_or_with_a_space_is_malformed() {
        assert!(request("GET / HTTP/1.1\r\nnocolon\r\n\r\n").is_err());
        assert!(request("GET / HTTP/1.1\r\nbad name: v\r\n\r\n").is_err());
        assert!(request("GET / HTTP/1.1\r\n: v\r\n\r\n").is_err());
    }

    #[test]
    fn framing_is_content_length_or_nothing() {
        assert_eq!(
            request("GET / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n")
                .expect_err("refused")
                .status,
            400
        );
        assert_eq!(
            request("GET / HTTP/1.1\r\nexpect: 100-continue\r\n\r\n")
                .expect_err("refused")
                .status,
            501
        );
        assert!(
            request("GET / HTTP/1.1\r\ncontent-length: 1\r\ncontent-length: 1\r\n\r\n").is_err(),
            "repeated"
        );
        assert!(
            request("GET / HTTP/1.1\r\ncontent-length: x\r\n\r\n").is_err(),
            "not a number"
        );
        assert!(
            request("GET / HTTP/1.1\r\ncontent-length: 5\r\n\r\nab").is_err(),
            "short body"
        );
    }

    #[test]
    fn a_line_over_the_cap_is_refused_with_its_status() {
        let long = format!("{}\r\n", "a".repeat(MAX_LINE + 1));
        assert_eq!(
            request(&format!("GET / HTTP/1.1\r\nx: {long}\r\n"))
                .expect_err("cap")
                .status,
            431
        );
        let fitted = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(MAX_TARGET));
        assert!(request(&fitted).is_err(), "the target cap");
    }

    #[test]
    fn a_cap_accepts_its_boundary_and_refuses_one_more_byte() {
        // The method cap: 8 bytes is a method, 9 is malformed.
        let eight = "A".repeat(MAX_METHOD);
        assert!(request(&format!("{eight} / HTTP/1.1\r\n\r\n")).is_ok());
        let nine = "A".repeat(MAX_METHOD + 1);
        assert!(request(&format!("{nine} / HTTP/1.1\r\n\r\n")).is_err());
        // The target cap: 2 KiB exactly is a target, 2 KiB + 1 is not.
        let target = format!("/{}", "a".repeat(MAX_TARGET - 1));
        assert_eq!(target.len(), MAX_TARGET);
        assert!(request(&format!("GET {target} HTTP/1.1\r\n\r\n")).is_ok());
        let longer = format!("/{}", "a".repeat(MAX_TARGET));
        assert!(request(&format!("GET {longer} HTTP/1.1\r\n\r\n")).is_err());
        // The body cap: MAX_BODY is read (and then runs out), MAX_BODY + 1
        // is refused before a byte of it is read.
        let large = format!("GET / HTTP/1.1\r\ncontent-length: {MAX_BODY}\r\n\r\nshort");
        assert_eq!(request(&large).expect_err("the body is short").status, 400);
        let too_large = format!("GET / HTTP/1.1\r\ncontent-length: {}\r\n\r\n", MAX_BODY + 1);
        assert_eq!(request(&too_large).expect_err("too large").status, 413);
    }

    #[test]
    fn a_cut_line_says_so_and_is_not_read_as_a_request() {
        // No newline at all: the runtime answers "a line ended without a
        // newline", not "the connection closed" and not a made-up line.
        let answer = request("GET / HTTP/1.1").expect_err("a cut line");
        assert_eq!(answer.status, 400);
        let envelope: serde_json::Value = serde_json::from_str(&answer.body).expect("an envelope");
        assert_eq!(
            field(&envelope, "error").and_then(|error| field(error, "message")),
            Some(&serde_json::Value::String(
                "a line ended without a newline".to_owned()
            )),
            "{}",
            answer.body
        );
        let empty = request("").expect_err("no request line");
        let envelope: serde_json::Value = serde_json::from_str(&empty.body).expect("an envelope");
        assert_eq!(
            field(&envelope, "error").and_then(|error| field(error, "message")),
            Some(&serde_json::Value::String(
                "the connection closed before a request line".to_owned()
            ))
        );
    }

    #[test]
    fn a_line_that_is_not_utf8_is_refused() {
        let mut bytes = b"GET / HTTP/1.1\r\nx: ".to_vec();
        bytes.push(0xff);
        bytes.extend_from_slice(b"\r\n\r\n");
        assert!(read(&mut Cursor::new(bytes)).is_err());
    }

    #[test]
    fn every_status_has_a_reason_and_the_kinds_map() {
        for (status, expected) in [
            (200, "OK"),
            (400, "Bad Request"),
            (401, "Unauthorized"),
            (403, "Forbidden"),
            (404, "Not Found"),
            (405, "Method Not Allowed"),
            (412, "Precondition Failed"),
            (413, "Content Too Large"),
            (423, "Locked"),
            (431, "Request Header Fields Too Large"),
            (501, "Not Implemented"),
            (505, "HTTP Version Not Supported"),
            (599, "Error"),
        ] {
            assert_eq!(reason(status), expected, "{status}");
        }
        for (kind, status) in [
            (ErrorKind::Ok, 200),
            (ErrorKind::Usage, 400),
            (ErrorKind::NoIndex, 409),
            (ErrorKind::NotFound, 404),
            (ErrorKind::LockHeld, 423),
            (ErrorKind::SchemaNewer, 412),
            (ErrorKind::Ambiguous, 409),
        ] {
            assert_eq!(status_for(kind), status, "{kind:?}");
        }
    }

    #[test]
    fn a_response_writes_its_head_and_body() {
        let response = Response::ok("{}".to_owned())
            .with_header("allow", "GET".to_owned())
            .with_status(405);
        let mut bytes = Vec::new();
        response.write_to(&mut bytes, Body::Full).expect("writes");
        let text = String::from_utf8(bytes).expect("utf-8");
        assert!(
            text.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
            "{text}"
        );
        assert!(
            text.contains("content-type: application/json\r\n"),
            "{text}"
        );
        assert!(text.contains("content-length: 2\r\n"), "{text}");
        assert!(text.contains("connection: close\r\n"), "{text}");
        assert!(text.contains("allow: GET\r\n"), "{text}");
        assert!(text.ends_with("\r\n\r\n{}"), "{text}");

        let mut head = Vec::new();
        response.write_to(&mut head, Body::Head).expect("writes");
        let text = String::from_utf8(head).expect("utf-8");
        assert!(text.ends_with("\r\n\r\n"), "no body: {text}");
    }

    #[test]
    fn a_failure_becomes_its_kinds_status_and_envelope() {
        let failure = Failure::new(ErrorKind::LockHeld, "held");
        let response = Response::failure(failure);
        assert_eq!(response.status, 423);
        let envelope: serde_json::Value =
            serde_json::from_str(&response.body).expect("an envelope");
        assert_eq!(
            field(&envelope, "ok"),
            Some(&serde_json::Value::Bool(false))
        );
        let error = field(&envelope, "error").expect("an error");
        assert_eq!(
            field(error, "kind"),
            Some(&serde_json::Value::String("lock_held".to_owned()))
        );
        assert_eq!(field(error, "exit"), Some(&serde_json::Value::from(4)));
    }

    #[test]
    fn a_crlf_is_stripped_and_a_bare_lf_is_accepted() {
        let parsed = request("GET / HTTP/1.1\nx: y\n\n").expect("parses");
        assert_eq!(parsed.header("x"), Some("y"));
    }
}
