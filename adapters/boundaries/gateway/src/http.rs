//! Minimal HTTP/1.1 messages for the HTTP gateway and the tool doubles.
//! Heads are parsed with `httparse`; bodies may be Content-Length, chunked
//! or (responses only) close-delimited. Responses can be relayed
//! incrementally so server-sent event streams pass through while being
//! decoded. HTTP/2 and TLS are not supported (recorded as gaps).

use std::io::{self, BufRead, BufReader, Write};

pub const MAX_HEAD: usize = 64 * 1024;
pub const MAX_BODY: usize = 16 * 1024 * 1024;
/// The model tape of a run (every request the agent sent, with its answer) is moved between the gateway and
/// Geometer as one body. A long run of an agent that resends a large prompt each turn passes `MAX_BODY`.
pub const MAX_TAPE_BODY: usize = 512 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

pub fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Read up to and including the blank line. None on clean EOF before any byte.
fn read_head<R: BufRead>(r: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut head = Vec::new();
    loop {
        let mut line = Vec::new();
        let n = r.read_until(b'\n', &mut line)?;
        if n == 0 {
            return if head.is_empty() { Ok(None) } else { Err(bad("connection closed inside a message head")) };
        }
        head.extend_from_slice(&line);
        if head.len() > MAX_HEAD {
            return Err(bad("message head too large"));
        }
        if line == b"\r\n" || line == b"\n" {
            if head.len() == line.len() {
                // Tolerate stray blank lines between keep-alive messages.
                head.clear();
                continue;
            }
            return Ok(Some(head));
        }
    }
}

fn collect(headers: &[httparse::Header]) -> Vec<(String, String)> {
    headers.iter().map(|h| (h.name.to_string(), String::from_utf8_lossy(h.value).into_owned())).collect()
}

enum Framing {
    Length(usize),
    Chunked,
    Close,
}

fn framing(headers: &[(String, String)], is_request: bool, max_body: usize) -> io::Result<Framing> {
    if header(headers, "transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked")) {
        return Ok(Framing::Chunked);
    }
    match header(headers, "content-length") {
        Some(n) => {
            let n: usize = n.trim().parse().map_err(|_| bad("bad content-length"))?;
            if n > max_body {
                return Err(bad("body too large"));
            }
            Ok(Framing::Length(n))
        }
        None if is_request => Ok(Framing::Length(0)),
        None => Ok(Framing::Close),
    }
}

pub fn read_request<R: BufRead>(r: &mut R) -> io::Result<Option<Request>> {
    read_request_max(r, MAX_BODY)
}

/// Like [`read_request`], with a smaller body limit (a request over it is an error "body too large").
pub fn read_request_max<R: BufRead>(r: &mut R, max_body: usize) -> io::Result<Option<Request>> {
    let Some(head) = read_head(r)? else { return Ok(None) };
    let mut hs = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut hs);
    match req.parse(&head).map_err(|e| bad(format!("request head: {e}")))? {
        httparse::Status::Complete(_) => {}
        httparse::Status::Partial => return Err(bad("partial request head")),
    }
    let headers = collect(req.headers);
    let method = req.method.unwrap_or("").to_string();
    let path = req.path.unwrap_or("").to_string();
    let mut body = Vec::new();
    read_body(r, framing(&headers, true, max_body)?, &mut |b| {
        body.extend_from_slice(b);
        if body.len() > max_body {
            return Err(bad("body too large"));
        }
        Ok(())
    })?;
    Ok(Some(Request { method, path, headers, body }))
}

/// Decode a body, handing each decoded piece to `sink` as it arrives.
/// Returns false when a close-delimited or chunked body ended early.
fn read_body<R: BufRead>(r: &mut R, f: Framing, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<bool> {
    match f {
        Framing::Length(mut n) => {
            let mut buf = [0u8; 8192];
            while n > 0 {
                let k = r.read(&mut buf[..n.min(8192)])?;
                if k == 0 {
                    return Ok(false);
                }
                sink(&buf[..k])?;
                n -= k;
            }
            Ok(true)
        }
        Framing::Chunked => loop {
            let mut line = String::new();
            if r.read_line(&mut line)? == 0 {
                return Ok(false);
            }
            let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16)
                .map_err(|_| bad("bad chunk size"))?;
            if size == 0 {
                // Trailers until the blank line.
                loop {
                    let mut t = String::new();
                    if r.read_line(&mut t)? == 0 || t == "\r\n" || t == "\n" {
                        return Ok(true);
                    }
                }
            }
            let mut chunk = vec![0u8; size];
            if r.read_exact(&mut chunk).is_err() {
                return Ok(false);
            }
            sink(&chunk)?;
            let mut crlf = [0u8; 2];
            if r.read_exact(&mut crlf).is_err() {
                return Ok(false);
            }
        },
        Framing::Close => {
            let mut buf = [0u8; 8192];
            loop {
                let k = r.read(&mut buf)?;
                if k == 0 {
                    return Ok(true);
                }
                sink(&buf[..k])?;
            }
        }
    }
}

/// Encode a request with a Content-Length body (hop-by-hop framing replaced).
pub fn write_request<W: Write>(w: &mut W, req: &Request) -> io::Result<()> {
    let mut out = format!("{} {} HTTP/1.1\r\n", req.method, req.path);
    for (k, v) in &req.headers {
        let lk = k.to_ascii_lowercase();
        if lk == "content-length" || lk == "transfer-encoding" || lk == "connection" {
            continue;
        }
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", req.body.len()));
    w.write_all(out.as_bytes())?;
    w.write_all(&req.body)?;
    w.flush()
}

pub fn write_response<W: Write>(w: &mut W, resp: &Response) -> io::Result<()> {
    let mut out = format!("HTTP/1.1 {} {}\r\n", resp.status, reason(resp.status));
    for (k, v) in &resp.headers {
        let lk = k.to_ascii_lowercase();
        if lk == "content-length" || lk == "transfer-encoding" || lk == "connection" {
            continue;
        }
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str(&format!("Content-Length: {}\r\n\r\n", resp.body.len()));
    w.write_all(out.as_bytes())?;
    w.write_all(&resp.body)?;
    w.flush()
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

pub fn json_response(status: u16, v: &serde_json::Value) -> Response {
    Response {
        status,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: serde_json::to_vec(v).unwrap(),
    }
}

/// What happened to a relayed response.
#[derive(Debug, Clone, PartialEq)]
pub struct Relayed {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// Decoded body as received from upstream (all of it, even if the
    /// client was cut off).
    pub body: Vec<u8>,
    /// Upstream delivered a complete message.
    pub upstream_complete: bool,
    /// Bytes of decoded body forwarded to the client before any cut.
    pub delivered: usize,
}

/// Read an upstream response and forward it to the client. `limit` cuts the
/// client off after that many decoded body bytes (None: forward all); when
/// `withhold` is set nothing at all is written to the client. The client
/// always receives chunked framing so streams stay incremental.
pub fn relay_response<R: BufRead, W: Write>(
    up: &mut R,
    client: &mut W,
    withhold: bool,
    limit: Option<usize>,
) -> io::Result<Relayed> {
    relay_response_with(up, client, withhold, limit, &mut |_| {})
}

/// Like [`relay_response`], but `before_end` runs with the complete relayed response
/// *before* the terminating chunk is written to the client. A recorder uses it to commit
/// its tape entry first, so a client that has read the whole answer can never observe a
/// tape that does not contain it yet (on Linux the client wins that race).
pub fn relay_response_with<R: BufRead, W: Write>(
    up: &mut R,
    client: &mut W,
    withhold: bool,
    limit: Option<usize>,
    before_end: &mut dyn FnMut(&Relayed),
) -> io::Result<Relayed> {
    relay_response_max(up, client, withhold, limit, before_end, MAX_BODY)
}

/// [`relay_response_with`] with its own bound on the upstream body (an error "body too large" past it).
pub fn relay_response_max<R: BufRead, W: Write>(
    up: &mut R,
    client: &mut W,
    withhold: bool,
    limit: Option<usize>,
    before_end: &mut dyn FnMut(&Relayed),
    max_body: usize,
) -> io::Result<Relayed> {
    let Some(head) = read_head(up)? else { return Err(bad("upstream closed before a response")) };
    let mut hs = [httparse::EMPTY_HEADER; 64];
    let mut resp = httparse::Response::new(&mut hs);
    match resp.parse(&head).map_err(|e| bad(format!("response head: {e}")))? {
        httparse::Status::Complete(_) => {}
        httparse::Status::Partial => return Err(bad("partial response head")),
    }
    let status = resp.code.unwrap_or(0);
    let headers = collect(resp.headers);
    let f = framing(&headers, false, max_body)?;
    if !withhold {
        let mut out = format!("HTTP/1.1 {status} {}\r\n", resp.reason.unwrap_or(""));
        for (k, v) in &headers {
            let lk = k.to_ascii_lowercase();
            if lk == "content-length" || lk == "transfer-encoding" || lk == "connection" {
                continue;
            }
            out.push_str(&format!("{k}: {v}\r\n"));
        }
        out.push_str("Transfer-Encoding: chunked\r\n\r\n");
        client.write_all(out.as_bytes())?;
        client.flush()?;
    }
    let mut body = Vec::new();
    let mut delivered = 0usize;
    let mut cut = withhold;
    let complete = read_body(up, f, &mut |b| {
        body.extend_from_slice(b);
        if cut {
            return Ok(());
        }
        let n = match limit {
            Some(l) if delivered + b.len() >= l => {
                cut = true;
                l - delivered
            }
            _ => b.len(),
        };
        if n > 0 {
            client.write_all(format!("{n:x}\r\n").as_bytes())?;
            client.write_all(&b[..n])?;
            client.write_all(b"\r\n")?;
            client.flush()?;
            delivered += n;
        }
        Ok(())
    })?;
    let relayed = Relayed { status, headers, body, upstream_complete: complete, delivered };
    before_end(&relayed);
    if !cut {
        client.write_all(b"0\r\n\r\n")?;
        client.flush()?;
    }
    Ok(relayed)
}

/// Read a whole response (client side, e.g. the fetch subcommand and tests).
pub fn read_response<R: BufRead>(r: &mut R) -> io::Result<Response> {
    read_response_max(r, MAX_BODY)
}

/// [`read_response`] with its own bound on the body.
pub fn read_response_max<R: BufRead>(r: &mut R, max_body: usize) -> io::Result<Response> {
    let mut sink = io::sink();
    let rel = relay_response_max(r, &mut sink, true, None, &mut |_| {}, max_body)?;
    Ok(Response { status: rel.status, headers: rel.headers, body: rel.body })
}

/// One request over a fresh connection (`Connection: close`).
pub fn fetch(addr: &str, req: &Request) -> io::Result<Response> {
    fetch_max(addr, req, MAX_BODY)
}

/// [`fetch`] with its own bound on the response body.
pub fn fetch_max(addr: &str, req: &Request, max_body: usize) -> io::Result<Response> {
    let mut s = std::net::TcpStream::connect(addr)?;
    write_request(&mut s, req)?;
    read_response_max(&mut BufReader::new(s), max_body)
}
