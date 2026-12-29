use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::Value;

pub fn parse_host_port(url: &str) -> String {
    url.trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_end_matches('/')
        .split('/')
        .next()
        .unwrap_or("127.0.0.1:8766")
        .to_owned()
}

pub fn http_request(
    arena_url: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout_s: u64,
) -> io::Result<(u16, Vec<u8>)> {
    let host_port = parse_host_port(arena_url);
    let connect_dur = Duration::from_secs(timeout_s.clamp(1, 10));
    let addr = host_port
        .to_socket_addrs()
        .map_err(|e| io::Error::other(format!("resolve {host_port} failed: {e}")))?
        .next()
        .ok_or_else(|| io::Error::other(format!("resolve {host_port} returned no addresses")))?;
    let mut stream = TcpStream::connect_timeout(&addr, connect_dur)
        .map_err(|e| io::Error::other(format!("connect {host_port} failed: {e}")))?;
    let dur = Some(Duration::from_secs(timeout_s.max(1)));
    let _ = stream.set_read_timeout(dur);
    let _ = stream.set_write_timeout(dur);

    let header = match body {
        Some(b) => format!(
            "{method} {path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            b.len()
        ),
        None => format!(
            "{method} {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n"
        ),
    };
    stream.write_all(header.as_bytes())?;
    if let Some(b) = body {
        stream.write_all(b)?;
    }

    let response = read_http_response(stream)?;
    Ok((response.status, response.body))
}

pub struct HttpResponse {
    pub status: u16,
    pub headers: String,
    pub body: Vec<u8>,
}

fn read_line(reader: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    reader.take(65536).read_line(&mut line)?;
    if !line.ends_with("\r\n") {
        return Err(io::Error::other("Truncated or oversized HTTP line"));
    }
    line.truncate(line.len() - 2);
    Ok(line)
}

/// Read exactly one HTTP/1.x response. Connection-close, fixed-length and
/// chunked bodies are common across the arena, PAT and ImageWAM servers.
pub fn read_http_response(stream: impl Read) -> io::Result<HttpResponse> {
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    let status = loop {
        let status_line = read_line(&mut reader)?;
        let status = status_line
            .split_ascii_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|s| (100..=599).contains(s))
            .ok_or_else(|| io::Error::other("Invalid HTTP status"))?;
        headers.clear();
        loop {
            let line = read_line(&mut reader)?;
            if line.is_empty() {
                break;
            }
            if headers.len() + line.len() > 65536 || !line.contains(':') {
                return Err(io::Error::other("Invalid or oversized HTTP headers"));
            }
            headers.push_str(&line);
            headers.push('\n');
        }
        if status >= 200 || status == 101 {
            break status;
        }
    };
    let mut length = None;
    let mut chunked = false;
    for (key, val) in headers.lines().filter_map(|s| s.split_once(':')) {
        if key.eq_ignore_ascii_case("transfer-encoding") {
            if !val.trim().eq_ignore_ascii_case("chunked") {
                return Err(io::Error::other("Unsupported HTTP transfer encoding"));
            }
            chunked = true;
        } else if key.eq_ignore_ascii_case("content-length") {
            let n = val.trim().parse::<usize>().map_err(io::Error::other)?;
            if length.replace(n).is_some_and(|old| old != n) {
                return Err(io::Error::other("Conflicting HTTP content lengths"));
            }
        }
    }
    let mut body = Vec::new();
    const MAX_BODY: usize = 256 * 1024 * 1024;
    if !matches!(status, 101 | 204 | 304) {
        if chunked {
            loop {
                let size = read_line(&mut reader)?;
                let hex = size.split(';').next().unwrap().trim();
                let count = usize::from_str_radix(hex, 16).map_err(io::Error::other)?;
                if count == 0 {
                    while !read_line(&mut reader)?.is_empty() {}
                    break;
                }
                if count > MAX_BODY - body.len() {
                    return Err(io::Error::other("HTTP response too large"));
                }
                let offset = body.len();
                body.resize(offset + count, 0);
                reader.read_exact(&mut body[offset..])?;
                let mut end = [0u8; 2];
                reader.read_exact(&mut end)?;
                if end != *b"\r\n" {
                    return Err(io::Error::other("Missing HTTP chunk terminator"));
                }
            }
        } else {
            let n = length.unwrap_or(MAX_BODY + 1);
            reader
                .take(n.min(MAX_BODY + 1) as u64)
                .read_to_end(&mut body)?;
            if body.len() > MAX_BODY || length.is_some_and(|n| n != body.len()) {
                return Err(io::Error::other("Truncated or oversized HTTP body"));
            }
        }
    }
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

pub fn http_json_timeout(
    arena_url: &str,
    method: &str,
    path: &str,
    payload: Option<&Value>,
    timeout_s: u64,
) -> io::Result<Value> {
    let body = payload
        .map(|v| serde_json::to_vec(v).map_err(io::Error::other))
        .transpose()?;
    let (status, bytes) = http_request(arena_url, method, path, body.as_deref(), timeout_s)?;
    if !(200..300).contains(&status) {
        let msg = String::from_utf8_lossy(&bytes);
        return Err(io::Error::other(format!(
            "Arena {method} {path} HTTP {status}: {msg}"
        )));
    }
    serde_json::from_slice(&bytes).map_err(|e| {
        io::Error::other(format!(
            "Invalid JSON from {method} {path}: {e} ({})",
            String::from_utf8_lossy(&bytes[..bytes.len().min(200)])
        ))
    })
}

pub fn http_json(
    arena_url: &str,
    method: &str,
    path: &str,
    payload: Option<&Value>,
) -> io::Result<Value> {
    http_json_timeout(arena_url, method, path, payload, 90)
}

pub fn http_bytes(arena_url: &str, path: &str) -> io::Result<Vec<u8>> {
    let (status, bytes) = http_request(arena_url, "GET", path, None, 30)?;
    if !(200..300).contains(&status) {
        return Err(io::Error::other(format!("Arena GET {path} HTTP {status}")));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_chunk_extensions_trailers_and_fixed_length_without_eof() {
        let response = read_http_response(
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: Chunked\r\nX-Node: 2\r\n\r\n3;ext=1\r\n{\"n\r\n4\r\n\":2}\r\n0\r\nX-Trailer: value\r\n\r\n".as_slice()
        ).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, br#"{"n":2}"#);
        assert!(response.headers.contains("X-Node: 2"));
        let fixed = read_http_response(
            b"HTTP/1.1 503 Busy\r\nContent-Length: 3\r\n\r\nbadextra".as_slice(),
        )
        .unwrap();
        assert_eq!(fixed.status, 503);
        assert_eq!(fixed.body, b"bad");
        let closed = read_http_response(b"HTTP/1.0 200 OK\r\n\r\nok".as_slice()).unwrap();
        assert_eq!(closed.body, b"ok");
    }

    #[test]
    fn refuses_truncated_or_malformed_replies() {
        for tail in [
            "2\r\n1",
            "2\r\n12\r\n",
            "non-hex\r\n",
            "1\r\nAxx0\r\n\r\n",
            "0\r\n",
        ] {
            let input = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{tail}");
            assert!(read_http_response(input.as_bytes()).is_err());
        }
        assert!(
            read_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n123".as_slice())
                .is_err()
        );
    }
}
