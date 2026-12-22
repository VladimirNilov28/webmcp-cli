//! Minimal HTTP/1.1 GET for the DevTools discovery endpoints (`/json/version`,
//! `/json/list`). Avoids pulling in an HTTP client for two loopback GETs.

use crate::error::{Error, Result};
use serde_json::Value;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const REQUEST_DEADLINE: Duration = Duration::from_secs(5);

/// GET `path` from `host:port` and parse the body as JSON. The whole exchange has a deadline.
pub async fn get_json(host: &str, port: u16, path: &str) -> Result<Value> {
    tokio::time::timeout(REQUEST_DEADLINE, get_json_inner(host, port, path))
        .await
        .map_err(|_| Error::Connect(format!("{host}:{port}{path} did not answer in time")))?
}

async fn get_json_inner(host: &str, port: u16, path: &str) -> Result<Value> {
    let mut stream = TcpStream::connect((host, port))
        .await
        .map_err(|e| Error::Connect(format!("{host}:{port}: {e}")))?;
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\nAccept: application/json\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await?;

    // Chrome may keep the socket open after the body even with "Connection: close", so stop
    // when the response is complete by its own framing instead of waiting for EOF.
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if response_complete(&raw) {
            break;
        }
    }

    let sep =
        find_header_end(&raw).ok_or_else(|| Error::Connect("malformed HTTP response".into()))?;
    let head = String::from_utf8_lossy(&raw[..sep]).to_ascii_lowercase();
    if !head.starts_with("http/1.1 200") && !head.starts_with("http/1.0 200") {
        let status = head.lines().next().unwrap_or("").to_owned();
        return Err(Error::Connect(format!(
            "{host}:{port}{path} returned '{status}'"
        )));
    }
    let body = &raw[sep + 4..];
    let body = if head.contains("transfer-encoding: chunked") {
        dechunk(body)?
    } else {
        body.to_vec()
    };
    Ok(serde_json::from_slice(&body)?)
}

fn find_header_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|w| w == b"\r\n\r\n")
}

/// True once headers are complete and the body matches Content-Length or ends with the
/// terminal chunk. Responses without framing are only complete at EOF.
fn response_complete(raw: &[u8]) -> bool {
    let Some(sep) = find_header_end(raw) else {
        return false;
    };
    let head = String::from_utf8_lossy(&raw[..sep]).to_ascii_lowercase();
    let body = &raw[sep + 4..];
    if head.contains("transfer-encoding: chunked") {
        return body.ends_with(b"0\r\n\r\n");
    }
    match head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse::<usize>().ok())
    {
        Some(len) => body.len() >= len,
        None => false,
    }
}

/// Decode a `Transfer-Encoding: chunked` body.
fn dechunk(mut data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = data
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| Error::Connect("truncated chunked body".into()))?;
        let size_str = std::str::from_utf8(&data[..line_end])
            .unwrap_or("0")
            .split(';')
            .next()
            .unwrap_or("0");
        let size = usize::from_str_radix(size_str.trim(), 16)
            .map_err(|_| Error::Connect("bad chunk size".into()))?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size {
            return Err(Error::Connect("truncated chunk".into()));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[(size + 2).min(data.len())..];
    }
}

#[cfg(test)]
mod tests {
    use super::{dechunk, response_complete};

    #[test]
    fn dechunks_body() {
        let body = b"5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\n\r\n";
        assert_eq!(dechunk(body).unwrap(), b"hello world");
    }

    #[test]
    fn rejects_truncated_chunk() {
        assert!(dechunk(b"9\r\nabc\r\n").is_err());
    }

    #[test]
    fn completion_by_framing() {
        assert!(response_complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}"
        ));
        assert!(!response_complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{}"
        ));
        assert!(response_complete(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n"
        ));
        assert!(!response_complete(b"HTTP/1.1 200 OK\r\n\r\n{}"));
    }
}
