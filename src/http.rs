//! A small HTTP/1.1 client: one request, one answer, one connection.
//!
//! It follows no redirects, keeps no cookies and speaks no TLS. A check sees
//! exactly what the service sent back.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

/// The most that is kept of a body.
pub const BODY_LIMIT: usize = crate::exec::OUTPUT_LIMIT;
/// The most the status line and headers may take together.
const HEAD_LIMIT: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct Request {
    pub addr: SocketAddr,
    pub method: String,
    /// The path and query, already encoded, sent as given.
    pub target: String,
    /// Sent as given. One with the name of a default header replaces it.
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// For the whole exchange, from connecting to the last byte.
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The status line and headers as they arrived.
    pub head: Vec<u8>,
    /// True when the body was longer than [`BODY_LIMIT`] and was cut.
    pub truncated: bool,
    /// From just before connecting to the last byte of the answer.
    pub wall: Duration,
}

impl Response {
    /// The value of a header, whatever the case of its name. A header sent
    /// more than once has its values joined with a comma.
    pub fn header(&self, name: &str) -> Option<String> {
        let values: Vec<&str> = self
            .headers
            .iter()
            .filter(|(existing, _)| existing.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .collect();
        (!values.is_empty()).then(|| values.join(", "))
    }
}

/// Why there is no answer to judge.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    Connect(String),
    TimedOut,
    /// The connection closed before a single byte came back.
    NoAnswer,
    Malformed(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Connect(reason) => write!(f, "could not connect to the service: {reason}"),
            Failure::TimedOut => write!(f, "the service did not answer in time"),
            Failure::NoAnswer => {
                write!(f, "the service closed the connection without answering")
            }
            Failure::Malformed(reason) => write!(f, "the answer was not valid HTTP: {reason}"),
        }
    }
}

/// Percent-encodes everything except letters, digits and `-_.~`, so a value
/// stays one piece of a path or a query whatever it contains.
pub fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Percent-encodes the characters that cannot travel in a header, such as a
/// line break, so a value cannot start a header of its own.
pub fn header_value(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    let mut utf8 = [0u8; 4];
    for c in text.chars() {
        if c.is_control() && c != '\t' {
            for byte in c.encode_utf8(&mut utf8).bytes() {
                safe.push_str(&format!("%{byte:02X}"));
            }
        } else {
            safe.push(c);
        }
    }
    safe
}

/// Sends one request and reads the whole answer.
pub fn send(request: &Request) -> Result<Response, Failure> {
    let started = Instant::now();
    let deadline = started + request.timeout;
    let stream =
        TcpStream::connect_timeout(&request.addr, request.timeout).map_err(
            |problem| match problem.kind() {
                ErrorKind::TimedOut | ErrorKind::WouldBlock => Failure::TimedOut,
                ErrorKind::ConnectionRefused => Failure::Connect("connection refused".to_string()),
                _ => Failure::Connect(problem.to_string()),
            },
        )?;
    let _ = stream.set_nodelay(true);

    // The request is written on its own thread, so that an answer sent
    // before the service has read all of it is still received.
    let mut out = stream
        .try_clone()
        .map_err(|problem| Failure::Connect(problem.to_string()))?;
    let _ = out.set_write_timeout(Some(request.timeout));
    let bytes = request_bytes(request);
    let writer = thread::spawn(move || {
        let _ = out.write_all(&bytes);
        let _ = out.flush();
    });

    let mut reader = Reader {
        stream: &stream,
        buffer: Vec::new(),
        start: 0,
        received: 0,
        deadline,
    };
    let answer = read_answer(&mut reader, request.method == "HEAD");
    let wall = started.elapsed();
    // This also frees the writer if the service never read the request.
    let _ = stream.shutdown(Shutdown::Both);
    let _ = writer.join();

    answer.map(|mut response| {
        response.wall = wall;
        response
    })
}

fn request_bytes(request: &Request) -> Vec<u8> {
    let defaults = [
        ("Host", request.addr.to_string()),
        (
            "User-Agent",
            format!("snaglist/{}", env!("CARGO_PKG_VERSION")),
        ),
        ("Accept", "*/*".to_string()),
    ];
    let mut head = format!("{} {} HTTP/1.1\r\n", request.method, request.target);
    for (name, value) in &defaults {
        let replaced = request
            .headers
            .iter()
            .any(|(given, _)| given.eq_ignore_ascii_case(name));
        if !replaced {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    for (name, value) in &request.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(body) = &request.body {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");

    let mut bytes = head.into_bytes();
    if let Some(body) = &request.body {
        bytes.extend_from_slice(body);
    }
    bytes
}

/// Reads from the connection with one deadline for everything.
struct Reader<'a> {
    stream: &'a TcpStream,
    buffer: Vec<u8>,
    /// Where the bytes not yet handed out begin.
    start: usize,
    /// How many bytes have arrived in all.
    received: usize,
    deadline: Instant,
}

impl Reader<'_> {
    fn unread(&self) -> &[u8] {
        &self.buffer[self.start..]
    }

    /// Waits for more bytes. `Ok(false)` means the connection has closed.
    fn more(&mut self) -> Result<bool, Failure> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Failure::TimedOut);
        }
        let _ = self.stream.set_read_timeout(Some(left));
        if self.start > 0 {
            self.buffer.drain(..self.start);
            self.start = 0;
        }
        let mut chunk = [0u8; 64 * 1024];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => return Ok(false),
                Ok(count) => {
                    self.buffer.extend_from_slice(&chunk[..count]);
                    self.received += count;
                    return Ok(true);
                }
                Err(problem) => match problem.kind() {
                    ErrorKind::Interrupted => {}
                    ErrorKind::WouldBlock | ErrorKind::TimedOut => return Err(Failure::TimedOut),
                    // A reset tells us no more than a close does.
                    _ => return Ok(false),
                },
            }
        }
    }

    /// The next line without its ending. `None` when the connection closed
    /// exactly where a line would have begun.
    fn line(&mut self) -> Result<Option<Vec<u8>>, Failure> {
        loop {
            if let Some(at) = self.unread().iter().position(|&byte| byte == b'\n') {
                let mut line = self.unread()[..at].to_vec();
                self.start += at + 1;
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(line));
            }
            if self.unread().len() > HEAD_LIMIT {
                return Err(Failure::Malformed(
                    "a line of the answer is longer than 256 KB".to_string(),
                ));
            }
            if !self.more()? {
                return if self.unread().is_empty() {
                    Ok(None)
                } else {
                    Err(Failure::Malformed(format!(
                        "the connection closed in the middle of a line: {}",
                        shown(self.unread())
                    )))
                };
            }
        }
    }

    /// Moves up to `count` bytes into the body and says how many it found
    /// before the connection closed.
    fn take(&mut self, count: usize, body: &mut Capped) -> Result<usize, Failure> {
        let mut found = 0;
        while found < count {
            if self.unread().is_empty() && !self.more()? {
                break;
            }
            let now = self.unread().len().min(count - found);
            body.push(&self.buffer[self.start..self.start + now]);
            self.start += now;
            found += now;
        }
        Ok(found)
    }
}

/// A body that keeps at most [`BODY_LIMIT`] bytes.
#[derive(Default)]
struct Capped {
    bytes: Vec<u8>,
    cut: bool,
}

impl Capped {
    fn push(&mut self, more: &[u8]) {
        let room = BODY_LIMIT - self.bytes.len();
        self.bytes.extend_from_slice(&more[..more.len().min(room)]);
        self.cut |= more.len() > room;
    }
}

struct Head {
    status: u16,
    headers: Vec<(String, String)>,
    raw: Vec<u8>,
}

fn read_answer(reader: &mut Reader, to_head: bool) -> Result<Response, Failure> {
    // An interim answer such as "100 Continue" comes before the real one.
    let head = loop {
        let head = read_head(reader)?;
        if !(100..200).contains(&head.status) || head.status == 101 {
            break head;
        }
    };
    let header = |name: &str| {
        head.headers
            .iter()
            .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };

    let mut body = Capped::default();
    let has_no_body = to_head || head.status < 200 || head.status == 204 || head.status == 304;
    if has_no_body {
        // Nothing follows, whatever the headers say.
    } else if header("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    {
        read_chunks(reader, &mut body)?;
    } else if let Some(length) = header("content-length") {
        let length: usize = length.trim().parse().map_err(|_| {
            Failure::Malformed(format!("the Content-Length is not a number: {length}"))
        })?;
        let found = reader.take(length, &mut body)?;
        if found < length {
            return Err(Failure::Malformed(format!(
                "the body ended after {found} of {length} bytes"
            )));
        }
    } else {
        reader.take(usize::MAX, &mut body)?;
    }

    Ok(Response {
        status: head.status,
        headers: head.headers,
        body: body.bytes,
        head: head.raw,
        truncated: body.cut,
        wall: Duration::ZERO,
    })
}

fn read_head(reader: &mut Reader) -> Result<Head, Failure> {
    let first = match reader.line()? {
        Some(line) => line,
        None if reader.received == 0 => return Err(Failure::NoAnswer),
        None => {
            return Err(Failure::Malformed(
                "the connection closed before the answer began".to_string(),
            ));
        }
    };
    let status_line = String::from_utf8_lossy(&first).into_owned();
    let mut words = status_line.split_whitespace();
    let status = match (words.next(), words.next()) {
        (Some(version), Some(code))
            if version.starts_with("HTTP/")
                && code.len() == 3
                && code.bytes().all(|b| b.is_ascii_digit()) =>
        {
            code.parse::<u16>().expect("three digits fit")
        }
        _ => {
            return Err(Failure::Malformed(format!(
                "it starts with {}, which is not a status line",
                shown(&first)
            )));
        }
    };

    let mut raw = first;
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let Some(line) = reader.line()? else {
            return Err(Failure::Malformed(
                "the connection closed before the headers ended".to_string(),
            ));
        };
        if line.is_empty() {
            break;
        }
        raw.extend_from_slice(b"\r\n");
        raw.extend_from_slice(&line);
        if raw.len() > HEAD_LIMIT {
            return Err(Failure::Malformed(
                "the headers are longer than 256 KB".to_string(),
            ));
        }
        let text = String::from_utf8_lossy(&line).into_owned();
        // A line that starts with a space continues the header above it.
        if text.starts_with([' ', '\t']) {
            if let Some((_, value)) = headers.last_mut() {
                value.push(' ');
                value.push_str(text.trim());
            }
            continue;
        }
        match text.split_once(':') {
            Some((name, value)) => {
                headers.push((name.trim().to_string(), value.trim().to_string()))
            }
            None => {
                return Err(Failure::Malformed(format!(
                    "a header has no colon: {}",
                    shown(&line)
                )));
            }
        }
    }
    Ok(Head {
        status,
        headers,
        raw,
    })
}

fn read_chunks(reader: &mut Reader, body: &mut Capped) -> Result<(), Failure> {
    let closed_early =
        || Failure::Malformed("the connection closed in the middle of a chunked body".to_string());
    loop {
        let line = reader.line()?.ok_or_else(closed_early)?;
        let text = String::from_utf8_lossy(&line).into_owned();
        // Anything after a semicolon is an extension, which says nothing here.
        let size_text = text.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| {
            Failure::Malformed(format!("a chunk's size is not a number: {}", shown(&line)))
        })?;
        if size == 0 {
            // Trailers, up to an empty line or the close.
            while let Some(trailer) = reader.line()? {
                if trailer.is_empty() {
                    break;
                }
            }
            return Ok(());
        }
        if reader.take(size, body)? < size {
            return Err(closed_early());
        }
        match reader.line()? {
            Some(rest) if rest.is_empty() => {}
            Some(_) => {
                return Err(Failure::Malformed(
                    "a chunk is longer than its size says".to_string(),
                ));
            }
            None => return Err(closed_early()),
        }
    }
}

/// A short, printable form of some bytes for an error message.
fn shown(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    crate::text::quote(&text.chars().take(80).collect::<String>())
}
