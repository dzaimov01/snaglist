//! The HTTP client, tried against small servers that live inside each test.
//! Every server listens on 127.0.0.1 and on a port the system picks.

use snaglist::http::{self, BODY_LIMIT, Failure, Request, Response};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Starts a server that handles exactly one connection.
fn serve_once(handle: impl FnOnce(TcpStream) + Send + 'static) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            handle(stream);
        }
    });
    addr
}

/// Reads one whole request: the head, then the body its Content-Length gives.
fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    let mut seen = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(at) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return seen,
            Ok(count) => seen.extend_from_slice(&chunk[..count]),
        }
    };
    let head = String::from_utf8_lossy(&seen[..head_end]).to_ascii_lowercase();
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map(|value| value.trim().parse().unwrap())
        .unwrap_or(0);
    while seen.len() < head_end + length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(count) => seen.extend_from_slice(&chunk[..count]),
        }
    }
    seen
}

/// A server that reads the request, writes these bytes and closes.
fn answering(bytes: impl Into<Vec<u8>>) -> SocketAddr {
    let bytes = bytes.into();
    serve_once(move |mut stream| {
        read_request(&mut stream);
        let _ = stream.write_all(&bytes);
    })
}

/// A server that writes these bytes and then keeps the connection open.
fn answering_then_idle(bytes: &'static str) -> SocketAddr {
    serve_once(move |mut stream| {
        read_request(&mut stream);
        let _ = stream.write_all(bytes.as_bytes());
        thread::sleep(Duration::from_secs(3));
    })
}

fn request(addr: SocketAddr, method: &str, target: &str) -> Request {
    Request {
        addr,
        method: method.to_string(),
        target: target.to_string(),
        headers: Vec::new(),
        body: None,
        timeout: Duration::from_secs(5),
    }
}

fn get(addr: SocketAddr) -> Result<Response, Failure> {
    http::send(&request(addr, "GET", "/"))
}

/// What the server received for one request.
fn sent(build: impl FnOnce(SocketAddr) -> Request) -> (String, SocketAddr) {
    let (to_test, from_server) = mpsc::channel();
    let addr = serve_once(move |mut stream| {
        let seen = read_request(&mut stream);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        let _ = to_test.send(String::from_utf8_lossy(&seen).into_owned());
    });
    http::send(&build(addr)).unwrap();
    (from_server.recv().unwrap(), addr)
}

// ---- what is sent

#[test]
fn a_plain_request_is_well_formed() {
    let (seen, addr) = sent(|addr| request(addr, "GET", "/quote?price=5"));
    assert!(
        seen.starts_with("GET /quote?price=5 HTTP/1.1\r\n"),
        "{seen}"
    );
    assert!(seen.contains(&format!("\r\nHost: {addr}\r\n")), "{seen}");
    assert!(seen.contains("\r\nConnection: close\r\n"), "{seen}");
    assert!(seen.contains("\r\nUser-Agent: snaglist/"), "{seen}");
    assert!(seen.contains("\r\nAccept: */*\r\n"), "{seen}");
    assert!(seen.ends_with("\r\n\r\n"), "{seen}");
    assert!(
        !seen.to_ascii_lowercase().contains("content-length"),
        "{seen}"
    );
}

#[test]
fn a_body_is_sent_with_its_length() {
    let (seen, _) = sent(|addr| Request {
        headers: vec![("Content-Type".to_string(), "application/json".to_string())],
        body: Some(b"{\"a\": 1}".to_vec()),
        ..request(addr, "POST", "/items")
    });
    assert!(seen.starts_with("POST /items HTTP/1.1\r\n"), "{seen}");
    assert!(seen.contains("\r\nContent-Length: 8\r\n"), "{seen}");
    assert!(
        seen.contains("\r\nContent-Type: application/json\r\n"),
        "{seen}"
    );
    assert!(seen.ends_with("\r\n\r\n{\"a\": 1}"), "{seen}");
}

#[test]
fn an_empty_body_still_states_its_length() {
    let (seen, _) = sent(|addr| Request {
        body: Some(Vec::new()),
        ..request(addr, "POST", "/items")
    });
    assert!(seen.contains("\r\nContent-Length: 0\r\n"), "{seen}");
}

#[test]
fn a_header_from_the_check_replaces_the_default_of_the_same_name() {
    let (seen, _) = sent(|addr| Request {
        headers: vec![
            ("accept".to_string(), "text/plain".to_string()),
            ("X-Shop-Key".to_string(), "k1".to_string()),
        ],
        ..request(addr, "GET", "/")
    });
    assert!(seen.contains("\r\naccept: text/plain\r\n"), "{seen}");
    assert!(!seen.contains("*/*"), "{seen}");
    assert!(seen.contains("\r\nX-Shop-Key: k1\r\n"), "{seen}");
}

#[test]
fn encode_leaves_only_plain_characters_as_they_are() {
    assert_eq!(http::encode("Az09-_.~"), "Az09-_.~");
    assert_eq!(
        http::encode("a b/../ü&=?#"),
        "a%20b%2F..%2F%C3%BC%26%3D%3F%23"
    );
    assert_eq!(http::encode("%2e\r\n"), "%252e%0D%0A");
    assert_eq!(http::encode(""), "");
}

#[test]
fn a_header_value_cannot_start_a_new_line() {
    assert_eq!(
        http::header_value("a\r\nX-Evil: 1\tb\u{7f}\u{0}"),
        "a%0D%0AX-Evil: 1\tb%7F%00"
    );
    assert_eq!(http::header_value("plain ü value"), "plain ü value");
}

// ---- what comes back

#[test]
fn an_answer_with_a_length_is_read_without_waiting_for_the_connection_to_close() {
    let addr = answering_then_idle(
        "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: 9\r\n\r\n{\"id\": 7}",
    );
    let started = Instant::now();
    let response = get(addr).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "waited for the close"
    );
    assert_eq!(response.status, 201);
    assert_eq!(response.body, b"{\"id\": 7}");
    assert_eq!(
        response.header("content-type").as_deref(),
        Some("application/json")
    );
    assert_eq!(
        response.header("Content-Type").as_deref(),
        Some("application/json")
    );
    assert_eq!(response.header("X-Missing"), None);
    assert!(!response.truncated);
}

#[test]
fn the_raw_head_is_kept_so_it_can_be_searched() {
    let response = get(answering(
        "HTTP/1.1 200 OK\r\nX-Debug: key=abc123\r\nContent-Length: 0\r\n\r\n",
    ))
    .unwrap();
    let head = String::from_utf8_lossy(&response.head).into_owned();
    assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
    assert!(head.contains("X-Debug: key=abc123"), "{head}");
}

#[test]
fn a_chunked_answer_is_put_back_together() {
    let addr = answering_then_idle(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n7;note=x\r\n, world\r\n0\r\nX-Trailer: t\r\n\r\n",
    );
    let started = Instant::now();
    let response = get(addr).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "waited for the close"
    );
    assert_eq!(response.body, b"hello, world");
}

#[test]
fn an_answer_without_a_length_runs_until_the_connection_closes() {
    let response = get(answering(
        "HTTP/1.0 200 OK\r\nServer: old\r\n\r\nall of this",
    ))
    .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"all of this");
}

#[test]
fn the_answer_to_head_has_no_body_whatever_its_length_says() {
    let addr = answering_then_idle("HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n");
    let started = Instant::now();
    let response = http::send(&request(addr, "HEAD", "/")).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "waited for a body"
    );
    assert_eq!(response.status, 200);
    assert!(response.body.is_empty());
}

#[test]
fn a_204_has_no_body() {
    let addr = answering_then_idle("HTTP/1.1 204 No Content\r\n\r\n");
    let started = Instant::now();
    let response = get(addr).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "waited for a body"
    );
    assert_eq!(response.status, 204);
    assert!(response.body.is_empty());
}

#[test]
fn an_interim_answer_is_skipped() {
    let response = get(answering(
        "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
    ))
    .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"ok");
}

#[test]
fn bare_line_feeds_are_accepted() {
    let response = get(answering("HTTP/1.0 200 OK\nContent-Length: 2\n\nhi")).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"hi");
}

#[test]
fn headers_given_twice_are_joined() {
    let response = get(answering(
        "HTTP/1.1 200 OK\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\nContent-Length: 0\r\n\r\n",
    ))
    .unwrap();
    assert_eq!(response.header("set-cookie").as_deref(), Some("a=1, b=2"));
}

#[test]
fn the_time_taken_covers_the_wait_for_the_answer() {
    let addr = serve_once(|mut stream| {
        read_request(&mut stream);
        thread::sleep(Duration::from_millis(200));
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
    });
    let response = get(addr).unwrap();
    assert!(
        response.wall >= Duration::from_millis(200),
        "{:?}",
        response.wall
    );
    assert!(
        response.wall < Duration::from_secs(2),
        "{:?}",
        response.wall
    );
}

#[test]
fn a_body_over_the_limit_is_cut_and_says_so() {
    let addr = serve_once(|mut stream| {
        read_request(&mut stream);
        let total = BODY_LIMIT + 10;
        let _ = stream
            .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\n\r\n").as_bytes());
        let block = vec![b'x'; 1024 * 1024];
        let mut left = total;
        while left > 0 {
            let now = left.min(block.len());
            if stream.write_all(&block[..now]).is_err() {
                return;
            }
            left -= now;
        }
    });
    let response = get(addr).unwrap();
    assert_eq!(response.body.len(), BODY_LIMIT);
    assert!(response.truncated);
}

#[test]
fn an_answer_sent_before_the_whole_request_was_read_still_arrives() {
    // What a server does with a request line it finds too long.
    let addr = serve_once(|mut stream| {
        let mut first = [0u8; 1024];
        let _ = stream.read(&mut first);
        let _ = stream.write_all(b"HTTP/1.1 414 URI Too Long\r\nContent-Length: 0\r\n\r\n");
        let _ = stream.shutdown(Shutdown::Write);
        thread::sleep(Duration::from_millis(300));
    });
    let response = http::send(&Request {
        body: Some(vec![b'A'; 8 * 1024 * 1024]),
        ..request(addr, "POST", "/")
    })
    .unwrap();
    assert_eq!(response.status, 414);
}

// ---- what can go wrong

#[test]
fn nothing_listening_is_a_failure_to_connect() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    match get(addr) {
        Err(Failure::Connect(reason)) => assert!(!reason.is_empty()),
        other => panic!("expected a failure to connect, got {other:?}"),
    }
}

#[test]
fn a_server_that_never_answers_times_out() {
    let addr = serve_once(|mut stream| {
        read_request(&mut stream);
        thread::sleep(Duration::from_secs(3));
    });
    let started = Instant::now();
    let result = http::send(&Request {
        timeout: Duration::from_millis(300),
        ..request(addr, "GET", "/")
    });
    assert!(matches!(result, Err(Failure::TimedOut)), "{result:?}");
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(300) && took < Duration::from_secs(2),
        "{took:?}"
    );
}

#[test]
fn a_body_that_stalls_times_out() {
    let addr = serve_once(|mut stream| {
        read_request(&mut stream);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npartial");
        thread::sleep(Duration::from_secs(3));
    });
    let result = http::send(&Request {
        timeout: Duration::from_millis(300),
        ..request(addr, "GET", "/")
    });
    assert!(matches!(result, Err(Failure::TimedOut)), "{result:?}");
}

#[test]
fn a_slow_trickle_cannot_stretch_the_timeout() {
    // Each read succeeds, but the whole answer would take far too long.
    let addr = serve_once(|mut stream| {
        read_request(&mut stream);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n");
        for _ in 0..100 {
            if stream.write_all(b"x").is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    let started = Instant::now();
    let result = http::send(&Request {
        timeout: Duration::from_millis(400),
        ..request(addr, "GET", "/")
    });
    assert!(matches!(result, Err(Failure::TimedOut)), "{result:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_connection_closed_without_a_word_is_no_answer() {
    let result = get(answering(""));
    assert!(matches!(result, Err(Failure::NoAnswer)), "{result:?}");
}

#[test]
fn an_answer_that_is_not_http_is_malformed() {
    match get(answering("hello there\r\n\r\n")) {
        Err(Failure::Malformed(reason)) => assert!(reason.contains("hello there"), "{reason}"),
        other => panic!("expected a malformed answer, got {other:?}"),
    }
}

#[test]
fn a_body_shorter_than_promised_is_malformed() {
    match get(answering(
        "HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc",
    )) {
        Err(Failure::Malformed(reason)) => {
            assert!(reason.contains("3 of 10"), "{reason}");
        }
        other => panic!("expected a malformed answer, got {other:?}"),
    }
}

#[test]
fn a_chunked_body_that_stops_early_is_malformed() {
    let result = get(answering(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel",
    ));
    assert!(matches!(result, Err(Failure::Malformed(_))), "{result:?}");
}

#[test]
fn failures_read_as_plain_sentences() {
    assert_eq!(
        Failure::NoAnswer.to_string(),
        "the service closed the connection without answering"
    );
    assert_eq!(
        Failure::Connect("connection refused".to_string()).to_string(),
        "could not connect to the service: connection refused"
    );
    assert_eq!(
        Failure::Malformed("the headers never ended".to_string()).to_string(),
        "the answer was not valid HTTP: the headers never ended"
    );
}
