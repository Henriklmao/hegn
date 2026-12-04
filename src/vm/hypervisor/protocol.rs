//! HTTP/1.1 framing for the Cloud Hypervisor Unix socket API.
//!
//! Responses are framed by `Content-Length` (or chunked encoding) so a VMM
//! that keeps the connection open cannot make hegn wait for EOF. Reads are
//! bounded so a stuck or malicious socket peer cannot make hegn buffer
//! unbounded data in memory.

use std::time::Duration;

use anyhow::Result;
use thiserror::Error;
use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;

/// API responses are small; bound reads so a stuck or malicious socket peer
/// cannot make hegn buffer unbounded data in memory.
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

pub const API_PREFIX: &str = "/api/v1";

#[derive(Debug, Error)]
pub enum Error {
    #[error("cloud-hypervisor io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("cloud-hypervisor returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("invalid cloud-hypervisor response: {0}")]
    Protocol(String),
    #[error("invalid cloud-hypervisor JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("cloud-hypervisor request timed out after {0:?}")]
    Timeout(Duration),
}

#[derive(Debug)]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) body: Vec<u8>,
}

pub(crate) fn check_status(status: u16, body: &[u8]) -> Result<()> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    Err(Error::Status {
        status,
        body: String::from_utf8_lossy(body).into_owned(),
    }
    .into())
}

/// Parsed HTTP response headers used identically by both the reader and the
/// response parser so framing cannot desynchronize.
#[derive(Debug, Clone, Copy)]
struct Framing {
    status: u16,
    content_length: Option<usize>,
    chunked: bool,
}

fn parse_headers(headers: &str) -> Result<Framing> {
    let mut lines = headers.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| Error::Protocol("empty response".into()))?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| Error::Protocol(format!("malformed status line: {status_line}")))?
        .parse::<u16>()
        .map_err(|_| Error::Protocol(format!("invalid status code in {status_line}")))?;

    let mut chunked = false;
    let mut content_length: Option<usize> = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim();
            let value = value.trim();
            if name.eq_ignore_ascii_case("transfer-encoding") {
                if value.eq_ignore_ascii_case("chunked") {
                    chunked = true;
                } else {
                    return Err(
                        Error::Protocol(format!("unsupported transfer-encoding: {value}")).into(),
                    );
                }
            } else if name.eq_ignore_ascii_case("content-length") {
                let parsed = value
                    .parse::<usize>()
                    .map_err(|_| Error::Protocol(format!("invalid content-length: {value}")))?;
                if let Some(prev) = content_length
                    && prev != parsed
                {
                    return Err(Error::Protocol("conflicting content-length headers".into()).into());
                }
                content_length = Some(parsed);
            }
        }
    }
    if chunked && content_length.is_some() {
        return Err(Error::Protocol(
            "response contains both Transfer-Encoding and Content-Length".into(),
        )
        .into());
    }
    Ok(Framing {
        status,
        content_length,
        chunked,
    })
}

fn check_response_complete(
    raw: &[u8],
    header_end: &mut Option<usize>,
    framing: &mut Option<Framing>,
    prev_len: usize,
) -> Result<bool> {
    if header_end.is_none() {
        let search_from = prev_len.saturating_sub(3);
        let Some(rel) = raw[search_from..]
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
        else {
            return Ok(false);
        };
        let end = search_from + rel;
        let headers = std::str::from_utf8(&raw[..end])
            .map_err(|_| Error::Protocol("headers are not UTF-8".into()))?;
        let parsed = parse_headers(headers)?;
        if let Some(length) = parsed.content_length {
            let needed = end
                .checked_add(4)
                .and_then(|offset| offset.checked_add(length))
                .ok_or_else(|| Error::Protocol("content length overflow".into()))?;
            if needed > MAX_RESPONSE_BYTES {
                return Err(Error::Protocol(format!(
                    "response exceeds {MAX_RESPONSE_BYTES} bytes"
                ))
                .into());
            }
        }
        *header_end = Some(end);
        *framing = Some(parsed);
    }

    let end = header_end.unwrap();
    let frame = framing.unwrap();
    if frame.status == 204 || frame.status == 304 || (100..200).contains(&frame.status) {
        return Ok(true);
    }
    if let Some(length) = frame.content_length {
        let needed = end + 4 + length;
        return Ok(raw.len() >= needed);
    }
    if frame.chunked {
        return Ok(chunked_body_complete(&raw[end + 4..]));
    }
    Ok(false)
}

/// Fast zero-allocation check for whether a chunked body has received its
/// terminating `0\r\n...\r\n` sequence.
fn chunked_body_complete(mut data: &[u8]) -> bool {
    loop {
        let Some(line_end) = data.windows(2).position(|w| w == b"\r\n") else {
            return false;
        };
        let Ok(size_line) = std::str::from_utf8(&data[..line_end]) else {
            return false;
        };
        let Ok(size) = usize::from_str_radix(size_line.split(';').next().unwrap_or("").trim(), 16)
        else {
            return false;
        };
        data = &data[line_end + 2..];
        if size == 0 {
            return data.starts_with(b"\r\n") || data.windows(4).any(|w| w == b"\r\n\r\n");
        }
        let Some(needed) = size.checked_add(2) else {
            return false;
        };
        if data.len() < needed {
            return false;
        }
        if &data[size..needed] != b"\r\n" {
            return false;
        }
        data = &data[needed..];
    }
}

/// Read one HTTP response from a persistent Cloud Hypervisor connection.
///
/// `read_to_end` is deliberately not used: the VMM may keep the socket open
/// even when the request asked for `Connection: close`. Framing the body with
/// `Content-Length` (or chunked encoding) lets the client return as soon as the
/// response is complete instead of waiting for EOF until the timeout.
pub(crate) async fn read_http_response(stream: &mut UnixStream) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    let mut header_end = None;
    let mut framing = None;
    let mut buffer = [0u8; 8 * 1024];
    loop {
        let read = stream.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        let prev_len = raw.len();
        raw.extend_from_slice(&buffer[..read]);
        if raw.len() > MAX_RESPONSE_BYTES {
            return Err(
                Error::Protocol(format!("response exceeds {MAX_RESPONSE_BYTES} bytes")).into(),
            );
        }
        if check_response_complete(&raw, &mut header_end, &mut framing, prev_len)? {
            return Ok(raw);
        }
    }
    if raw.is_empty() {
        return Err(Error::Protocol("empty response".into()).into());
    }
    Ok(raw)
}

/// Synchronous equivalent of [`read_http_response`] for blocking status probes,
/// avoiding per-call Tokio runtime construction.
pub(crate) fn read_http_response_blocking(
    stream: &mut std::os::unix::net::UnixStream,
) -> Result<Vec<u8>> {
    use std::io::Read;

    let mut raw = Vec::new();
    let mut header_end = None;
    let mut framing = None;
    let mut buffer = [0u8; 8 * 1024];
    loop {
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        let prev_len = raw.len();
        raw.extend_from_slice(&buffer[..read]);
        if raw.len() > MAX_RESPONSE_BYTES {
            return Err(
                Error::Protocol(format!("response exceeds {MAX_RESPONSE_BYTES} bytes")).into(),
            );
        }
        if check_response_complete(&raw, &mut header_end, &mut framing, prev_len)? {
            return Ok(raw);
        }
    }
    if raw.is_empty() {
        return Err(Error::Protocol("empty response".into()).into());
    }
    Ok(raw)
}

pub(crate) fn parse_http_response(raw: &[u8]) -> Result<HttpResponse> {
    if raw.len() > MAX_RESPONSE_BYTES {
        return Err(Error::Protocol(format!("response exceeds {MAX_RESPONSE_BYTES} bytes")).into());
    }
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| Error::Protocol("missing header terminator".into()))?;
    let headers = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| Error::Protocol("headers are not UTF-8".into()))?;
    let framing = parse_headers(headers)?;

    let remainder = &raw[header_end + 4..];
    let body = if framing.chunked {
        decode_chunked(remainder)?
    } else if let Some(length) = framing.content_length {
        if remainder.len() < length {
            return Err(Error::Protocol(format!(
                "body truncated: expected {length} bytes, got {}",
                remainder.len()
            ))
            .into());
        }
        remainder[..length].to_vec()
    } else {
        remainder.to_vec()
    };

    Ok(HttpResponse {
        status: framing.status,
        body,
    })
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = data
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| Error::Protocol("chunk size missing CRLF".into()))?;
        let size_line = std::str::from_utf8(&data[..line_end])
            .map_err(|_| Error::Protocol("chunk size is not UTF-8".into()))?;
        let size = usize::from_str_radix(size_line.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| Error::Protocol(format!("invalid chunk size: {size_line}")))?;
        data = &data[line_end + 2..];
        if size == 0 {
            // Require the terminating CRLF (or trailer section ending in CRLFCRLF).
            if data.starts_with(b"\r\n") || data.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
            return Err(Error::Protocol("chunked body missing terminating CRLF".into()).into());
        }
        let Some(needed) = size.checked_add(2) else {
            return Err(Error::Protocol(format!("chunk size overflow: {size_line}")).into());
        };
        if data.len() < needed {
            return Err(Error::Protocol("chunk truncated".into()).into());
        }
        if &data[size..needed] != b"\r\n" {
            return Err(Error::Protocol("chunk payload missing trailing CRLF".into()).into());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[needed..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_oversized_responses() {
        let mut raw = b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n".to_vec();
        raw.resize(MAX_RESPONSE_BYTES + 1, b'x');
        let err = format!("{:#}", parse_http_response(&raw).unwrap_err());
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn decodes_chunked_bodies() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n4\r\n:1}\n\r\n0\r\n\r\n";
        let parsed = parse_http_response(raw).unwrap();
        assert_eq!(parsed.status, 200);
        assert_eq!(parsed.body, b"{\"a\":1}\n");
    }

    #[test]
    fn rejects_chunk_size_overflow() {
        let raw = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
            usize::MAX
        );
        let err = format!("{:#}", parse_http_response(raw.as_bytes()).unwrap_err());
        assert!(err.contains("chunk size overflow"), "{err}");
    }

    #[test]
    fn rejects_truncated_responses() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort";
        assert!(parse_http_response(raw).is_err());
    }

    #[test]
    fn rejects_ambiguous_framing_and_malformed_chunks() {
        let dual =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 0\r\n\r\n0\r\n\r\n";
        assert!(parse_http_response(dual).is_err());

        let conflicting = b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab";
        assert!(parse_http_response(conflicting).is_err());

        let missing_final_crlf = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n";
        assert!(parse_http_response(missing_final_crlf).is_err());

        let bad_chunk_delim =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\naXX0\r\n\r\n";
        assert!(parse_http_response(bad_chunk_delim).is_err());
    }
}
