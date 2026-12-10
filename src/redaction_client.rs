// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Call the local daemon to check fields selected by the Trail decoder.
//! The caller supplies its trusted endpoint and the identity issued by that daemon.
//! A loopback address identifies this machine; the caller must establish which
//! daemon owns that endpoint before sending stored text or its identity.

use crate::checked_write::{MAX_BODY, MAX_TEXTS};
use crate::error::{value, Error, Result};
use serde::Deserialize;
use socket2::{Domain, SockAddr, Socket, Type};
use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::path::{Component, Path};
use std::time::{Duration, Instant};

const MAX_HEADER: usize = 8 * 1024;
// The daemon can expand a twelve-byte registered value to a bounded connection label.
const MAX_REPLY: usize = MAX_BODY * 8;
const DEADLINE: Duration = Duration::from_secs(3);

fn unavailable() -> Error {
    Error::Value("Trail could not check text with the local daemon".into())
}

/// A Unix socket or numeric loopback endpoint. This client never follows redirects
/// or uses DNS, HTTP proxies, session discovery, or credential providers.
pub struct LocalRedactor {
    addr: SockAddr,
    domain: Domain,
    host: String,
}

impl LocalRedactor {
    pub fn new(endpoint: &str) -> Result<Self> {
        if let Some(raw) = endpoint.strip_prefix("unix://").or_else(|| endpoint.strip_prefix("http+unix://")) {
            let path = Path::new(raw);
            if !path.is_absolute() || raw.chars().any(char::is_control) || path.components().any(|p| p == Component::ParentDir) {
                return value("Trail needs an absolute local daemon socket path");
            }
            return Ok(Self {
                addr: SockAddr::unix(path).map_err(|_| unavailable())?,
                domain: Domain::UNIX,
                host: "localhost".into(),
            });
        }
        let authority = endpoint.strip_prefix("http://").ok_or_else(unavailable)?;
        let authority = authority.strip_suffix('/').unwrap_or(authority);
        let addr: SocketAddr = if let Some(port) = authority.strip_prefix("localhost:") {
            SocketAddr::from(([127, 0, 0, 1], port.parse().map_err(|_| unavailable())?))
        } else {
            authority.parse().map_err(|_| unavailable())?
        };
        if !addr.ip().is_loopback() || addr.port() == 0 {
            return value("Trail needs a local daemon endpoint");
        }
        Ok(Self {
            addr: SockAddr::from(addr),
            domain: Domain::for_address(addr),
            host: addr.to_string(),
        })
    }

    /// Send one authenticated batch to the daemon. A failed, incomplete, or
    /// malformed reply returns an error without including input or response text.
    // spec[impl connection.redact.daemon-only]
    pub fn check(&self, bearer: &str, texts: &[&str]) -> Result<Vec<String>> {
        if bearer.is_empty() || bearer.len() > 4096 || !bearer.bytes().all(|b| b.is_ascii_graphic()) {
            return value("Trail needs a local daemon identity");
        }
        if texts.is_empty() || texts.len() > MAX_TEXTS || texts.iter().map(|s| s.len()).sum::<usize>() > MAX_BODY {
            return value("Invalid size for a Trail text check");
        }
        let body = serde_json::to_vec(&serde_json::json!({"texts": texts})).map_err(|_| unavailable())?;
        if body.len() > MAX_BODY {
            return value("Invalid size for a Trail text check");
        }
        let until = Instant::now() + DEADLINE;
        let mut socket = Socket::new(self.domain, Type::STREAM, None).map_err(|_| unavailable())?;
        socket.connect_timeout(&self.addr, remaining(until)?).map_err(|_| unavailable())?;
        // A Unix peer can close after writing its response. On macOS, changing
        // SO_RCVTIMEO on the disconnected socket can fail even with unread bytes.
        // Nonblocking reads drain those bytes. Poll only when a read/write would block.
        socket.set_nonblocking(true).map_err(|_| unavailable())?;
        let head = format!("POST /v2/redact HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {bearer}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", self.host, body.len());
        for data in [head.as_bytes(), &body] {
            let mut rest = data;
            while !rest.is_empty() {
                let n = io_before(&mut socket, until, libc::POLLOUT, |s| s.write(rest))?;
                if n == 0 {
                    return Err(unavailable());
                }
                rest = &rest[n..];
            }
        }
        let mut wire = Vec::new();
        let mut chunk = [0; 4096];
        let mut body_at = None;
        loop {
            let n = io_before(&mut socket, until, libc::POLLIN, |s| s.read(&mut chunk))?;
            if n == 0 {
                return Err(unavailable());
            }
            let previous = wire.len();
            wire.extend_from_slice(&chunk[..n]);
            if body_at.is_none() {
                let start = previous.saturating_sub(3);
                if let Some(pos) = wire[start..].windows(4).position(|w| w == b"\r\n\r\n") {
                    let header_end = start + pos + 4;
                    if header_end > MAX_HEADER {
                        return Err(unavailable());
                    }
                    body_at = Some((header_end, response_length(&wire[..header_end])?));
                } else if wire.len() >= MAX_HEADER {
                    return Err(unavailable());
                }
            }
            if let Some((start, len)) = body_at {
                let bytes = &wire[start..];
                if bytes.len() > len {
                    return Err(unavailable());
                }
                if bytes.len() == len {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Reply {
                        texts: Vec<String>,
                    }
                    let reply: Reply = serde_json::from_slice(bytes).map_err(|_| unavailable())?;
                    if reply.texts.len() != texts.len() {
                        return Err(unavailable());
                    }
                    return Ok(reply.texts);
                }
            }
        }
    }
}

fn remaining(until: Instant) -> Result<Duration> {
    until
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(unavailable)
}

fn io_before(
    socket: &mut Socket,
    until: Instant,
    events: libc::c_short,
    mut io: impl FnMut(&mut Socket) -> io::Result<usize>,
) -> Result<usize> {
    loop {
        remaining(until)?;
        match io(socket) {
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => return Err(unavailable()),
        }
        let mut fd = libc::pollfd {
            fd: socket.as_raw_fd(),
            events,
            revents: 0,
        };
        let millis = remaining(until)?.as_millis().max(1) as libc::c_int;
        // SAFETY: fd is one initialized pollfd, and socket owns its descriptor throughout this call.
        let ready = unsafe { libc::poll(&mut fd, 1, millis) };
        if ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return Err(unavailable());
        }
    }
}

fn response_length(bytes: &[u8]) -> Result<usize> {
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut response = httparse::Response::new(&mut headers);
    if response.parse(bytes).map_err(|_| unavailable())?.is_partial() || response.code != Some(200) {
        return Err(unavailable());
    }
    let mut length = None;
    let mut json = false;
    for header in response.headers {
        if header.name.eq_ignore_ascii_case("content-length") {
            if length.is_some() || !header.value.iter().all(u8::is_ascii_digit) {
                return Err(unavailable());
            }
            length = std::str::from_utf8(header.value)
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|n| *n <= MAX_REPLY);
            if length.is_none() {
                return Err(unavailable());
            }
        } else if header.name.eq_ignore_ascii_case("content-type") {
            if json || !header.value.eq_ignore_ascii_case(b"application/json") {
                return Err(unavailable());
            }
            json = true;
        } else if header.name.eq_ignore_ascii_case("transfer-encoding") || header.name.eq_ignore_ascii_case("content-encoding") {
            return Err(unavailable());
        }
    }
    length.filter(|_| json).ok_or_else(unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn request(mut io: impl Read) -> Vec<String> {
        let mut input = BufReader::new(&mut io);
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        assert_eq!(line, "POST /v2/redact HTTP/1.1\r\n");
        let mut length = 0;
        let mut authorized = false;
        loop {
            line.clear();
            assert_ne!(input.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (name, field) = line.split_once(':').unwrap();
            if name.eq_ignore_ascii_case("Authorization") {
                authorized = field.trim() == "Bearer generated-only-identity";
            }
            if name.eq_ignore_ascii_case("Content-Length") {
                length = field.trim().parse::<usize>().unwrap();
            }
        }
        assert!(authorized);
        assert!(length <= MAX_BODY);
        let mut body = vec![0; length];
        input.read_exact(&mut body).unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(doc.as_object().unwrap().len(), 1);
        serde_json::from_value(doc["texts"].clone()).unwrap()
    }

    fn json_response(body: &[u8]) -> Vec<u8> {
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend(body);
        response
    }

    // spec[verify connection.redact.daemon-only]
    #[test]
    fn local_loopback_exchanges_only_selected_text_with_the_given_caller_identity() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let peer = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            assert_eq!(request(&sock), ["synthetic text", "🌿"]);
            sock.write_all(&json_response(br#"{"texts":["[checked]","second"]}"#)).unwrap();
        });
        let api = LocalRedactor::new(&format!("http://{addr}")).unwrap();
        assert_eq!(
            api.check("generated-only-identity", &["synthetic text", "🌿"]).unwrap(),
            ["[checked]", "second"]
        );
        peer.join().unwrap();
    }

    #[test]
    fn local_socket_accepts_the_same_wire_contract() {
        use std::os::unix::net::UnixListener;
        let root = crate::index::tests::Scratch::new();
        let path = root.0.join("local.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let peer = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            assert_eq!(request(&conn), ["generated socket fixture"]);
            let wire = json_response(br#"{"texts":["checked socket output"]}"#);
            for chunk in wire.chunks(3) {
                conn.write_all(chunk).unwrap();
            }
        });
        let api = LocalRedactor::new(&format!("unix://{}", path.display())).unwrap();
        assert_eq!(
            api.check("generated-only-identity", &["generated socket fixture"]).unwrap(),
            ["checked socket output"]
        );
        peer.join().unwrap();
    }

    #[test]
    fn queued_response_bytes_remain_readable_after_a_unix_peer_closes() {
        let (client, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let fd: std::os::fd::OwnedFd = client.into();
        let mut client = Socket::from(fd);
        client.set_nonblocking(true).unwrap();
        peer.write_all(b"two chunks").unwrap();
        drop(peer);
        let mut buf = [0; 5];
        let until = Instant::now() + DEADLINE;
        assert_eq!(io_before(&mut client, until, libc::POLLIN, |s| s.read(&mut buf)).unwrap(), 5);
        assert_eq!(&buf, b"two c");
        assert_eq!(io_before(&mut client, until, libc::POLLIN, |s| s.read(&mut buf)).unwrap(), 5);
        assert_eq!(&buf, b"hunks");
        assert_eq!(io_before(&mut client, until, libc::POLLIN, |s| s.read(&mut buf)).unwrap(), 0);
        assert!(io_before(&mut client, Instant::now(), libc::POLLIN, |_| panic!("attempt beyond deadline")).is_err());
    }

    #[test]
    fn a_busy_local_daemon_leaves_the_native_source_ready_for_a_checked_retry() {
        use crate::index::tests::{native, Scratch};
        use crate::index::{open_db, sync_file, sync_file_checked, SyncOptions};
        use std::os::unix::net::UnixListener;
        let root = Scratch::new();
        let path = root.0.join("retry.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let api = LocalRedactor::new(&format!("unix://{}", path.display())).unwrap();
        let db = open_db(":memory:").unwrap();
        let opts = SyncOptions {
            keep_text: true,
            ..Default::default()
        };
        let rows = native("synthetic-retry");
        let source = root.write("source.jsonl", &rows[..2], false);
        sync_file(&db, "codex", &source, &opts).unwrap();
        let cursor = || db.query_row("SELECT cursor FROM sources", [], |row| row.get::<_, u64>(0)).unwrap();
        let before = cursor();
        root.write("source.jsonl", &rows[2..], true);
        let peer = std::thread::spawn(move || {
            let mut fail_once = true;
            for stream in listener.incoming() {
                let mut socket = stream.unwrap();
                let texts = request(&socket);
                assert!(!texts
                    .iter()
                    .any(|s| s.contains("TOOL-ARG-SECRET") || s.contains("TOOL-OUTPUT-SECRET") || s == "intermediate"));
                if fail_once && texts.iter().any(|s| s == "Verified result.") {
                    socket.write_all(b"HTTP/1.1 429 Busy\r\nContent-Length: 0\r\n\r\n").unwrap();
                    fail_once = false;
                    continue;
                }
                let checkpoint = texts.iter().any(|s| s.contains("\"parser_revision\""));
                let accepted: Vec<_> = texts
                    .into_iter()
                    .map(|s| s.replace("Verified result.", "[connection fixture]"))
                    .collect();
                socket
                    .write_all(&json_response(&serde_json::to_vec(&serde_json::json!({"texts":accepted})).unwrap()))
                    .unwrap();
                if checkpoint {
                    assert!(!fail_once);
                    break;
                }
            }
        });
        let check = |texts: &[&str]| api.check("generated-only-identity", texts);
        assert!(sync_file_checked(&db, "codex", &source, &opts, &check).is_err());
        assert_eq!(cursor(), before);
        assert_eq!(
            db.query_row("SELECT count(*) FROM exchanges", [], |row| row.get::<_, usize>(0))
                .unwrap(),
            0
        );
        sync_file_checked(&db, "codex", &source, &opts, &check).unwrap();
        assert_eq!(cursor(), std::fs::metadata(source).unwrap().len());
        assert_eq!(
            db.query_row("SELECT final FROM exchanges", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "[connection fixture]"
        );
        peer.join().unwrap();
    }

    #[test]
    fn failed_and_ambiguous_replies_are_never_a_clearance() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = LocalRedactor::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let replies = [
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
            b"HTTP/1.1 429 Busy\r\nContent-Length: 0\r\n\r\n".to_vec(),
            b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n".to_vec(),
            b"HTTP/1.1 302 Moved\r\nLocation: http://example.invalid/\r\nContent-Length: 0\r\n\r\n".to_vec(),
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 999999999\r\n\r\n".to_vec(),
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n".to_vec(),
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nContent-Length: 0\r\n\r\n".to_vec(),
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 10\r\n\r\nshort".to_vec(),
            vec![b'a'; MAX_HEADER + 1],
            json_response(br#"{"texts":[]}"#),
            json_response(br#"{"texts":["extra","value"]}"#),
            json_response(br#"{"texts":["first"],"texts":["duplicate"]}"#),
            json_response(br#"{"texts":["one"],"other":"untrusted fixture"}"#),
            json_response(br#"{"texts":[42]}"#),
            json_response(b"invalid fixture reply"),
        ];
        let expected = replies.len();
        let peer = std::thread::spawn(move || {
            for reply in replies {
                let (mut socket, _) = listener.accept().unwrap();
                assert_eq!(request(&socket), ["synthetic private input"]);
                socket.write_all(&reply).unwrap();
            }
        });
        for _ in 0..expected {
            let error = api.check("generated-only-identity", &["synthetic private input"]).unwrap_err();
            assert_eq!(error.to_string(), "Trail could not check text with the local daemon");
        }
        peer.join().unwrap();
    }

    #[test]
    fn invalid_endpoint_bearer_and_size_are_rejected_before_connect() {
        for endpoint in [
            "http://example.invalid:80",
            "http://192.0.2.1:7845",
            "https://127.0.0.1:7845",
            "http://127.0.0.1:7845/private",
            "unix://relative",
            "unix:///tmp/../elsewhere",
            "http://127.0.0.1:0",
        ] {
            assert!(LocalRedactor::new(endpoint).is_err());
        }
        assert!(LocalRedactor::new("http://[::1]:7845").is_ok());
        assert_eq!(LocalRedactor::new("http://localhost:7845/").unwrap().host, "127.0.0.1:7845");
        assert!(LocalRedactor::new("http+unix:///tmp/example-daemon.sock").is_ok());
        let socket = LocalRedactor::new("http://127.0.0.1:1").unwrap();
        for token in ["", "bad\r\nidentity", "space identity"] {
            assert!(socket.check(token, &["test"]).unwrap_err().to_string().contains("identity"));
        }
        assert!(socket
            .check("generated-only-identity", &["x"; 65])
            .unwrap_err()
            .to_string()
            .contains("size"));
        assert!(socket
            .check("generated-only-identity", &["\n".repeat(40_000).as_str()])
            .unwrap_err()
            .to_string()
            .contains("size"));
    }
}
