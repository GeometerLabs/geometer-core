//! Postgres v3 wire framing and message field decoding.
//!
//! Frontend messages start untagged (startup, SSLRequest, GSSENCRequest,
//! CancelRequest) and are tagged afterwards; backend messages are always
//! tagged. The framer is incremental and keeps the exact bytes so the proxy
//! can forward them unchanged (or re-encoded when an attribution carrier is
//! stripped).

use geo_contracts::Value;

pub const SSL_REQUEST: u32 = 80877103;
pub const GSSENC_REQUEST: u32 = 80877104;
pub const CANCEL_REQUEST: u32 = 80877102;
pub const PROTOCOL_V3: u32 = 196608;
/// Upper bound for one message (Postgres' own limit is 1 GiB; a query larger
/// than this is forwarded but not decoded).
pub const MAX_DECODE: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Msg {
    /// Message type byte; 0 for untagged startup-phase messages.
    pub tag: u8,
    /// Body without type byte and length.
    pub body: Vec<u8>,
    /// Exact bytes as they appeared on the wire.
    pub raw: Vec<u8>,
}

impl Msg {
    pub fn tagged(tag: u8, body: Vec<u8>) -> Msg {
        let mut raw = vec![tag];
        raw.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
        raw.extend_from_slice(&body);
        Msg { tag, body, raw }
    }

    /// Code of an untagged startup-phase message.
    pub fn startup_code(&self) -> Option<u32> {
        (self.tag == 0 && self.body.len() >= 4).then(|| u32::from_be_bytes(self.body[..4].try_into().unwrap()))
    }
}

pub struct Framer {
    buf: Vec<u8>,
    /// Frontend only: still in the untagged startup phase.
    untagged: bool,
}

impl Framer {
    pub fn frontend() -> Framer {
        Framer { buf: vec![], untagged: true }
    }
    pub fn backend() -> Framer {
        Framer { buf: vec![], untagged: false }
    }

    /// Append bytes and return every complete message.
    pub fn push(&mut self, data: &[u8]) -> Vec<Msg> {
        self.buf.extend_from_slice(data);
        let mut out = vec![];
        loop {
            if self.untagged {
                if self.buf.len() < 4 {
                    break;
                }
                let len = u32::from_be_bytes(self.buf[..4].try_into().unwrap()) as usize;
                if len < 4 || self.buf.len() < len {
                    break;
                }
                let raw: Vec<u8> = self.buf.drain(..len).collect();
                let m = Msg { tag: 0, body: raw[4..].to_vec(), raw };
                // After a real startup message the stream becomes tagged;
                // SSL/GSS requests are followed by another untagged message.
                if m.startup_code() == Some(PROTOCOL_V3) || m.startup_code() == Some(CANCEL_REQUEST) {
                    self.untagged = false;
                }
                out.push(m);
            } else {
                if self.buf.len() < 5 {
                    break;
                }
                let len = u32::from_be_bytes(self.buf[1..5].try_into().unwrap()) as usize;
                if len < 4 || self.buf.len() < len + 1 {
                    break;
                }
                let raw: Vec<u8> = self.buf.drain(..len + 1).collect();
                out.push(Msg { tag: raw[0], body: raw[5..].to_vec(), raw });
            }
        }
        out
    }
}

/// Cursor over a message body.
pub struct Rd<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Rd<'a> {
    pub fn new(b: &'a [u8]) -> Rd<'a> {
        Rd { b, i: 0 }
    }
    pub fn cstr(&mut self) -> Option<String> {
        let end = self.b[self.i..].iter().position(|&c| c == 0)?;
        let s = String::from_utf8_lossy(&self.b[self.i..self.i + end]).into_owned();
        self.i += end + 1;
        Some(s)
    }
    pub fn i16(&mut self) -> Option<i16> {
        let v = i16::from_be_bytes(self.b.get(self.i..self.i + 2)?.try_into().ok()?);
        self.i += 2;
        Some(v)
    }
    pub fn i32(&mut self) -> Option<i32> {
        let v = i32::from_be_bytes(self.b.get(self.i..self.i + 4)?.try_into().ok()?);
        self.i += 4;
        Some(v)
    }
    pub fn u32(&mut self) -> Option<u32> {
        self.i32().map(|v| v as u32)
    }
    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let v = self.b.get(self.i..self.i + n)?;
        self.i += n;
        Some(v)
    }
}

/// Parse: (statement name, query, parameter type oids).
pub fn parse_msg(body: &[u8]) -> Option<(String, String, Vec<u32>)> {
    let mut r = Rd::new(body);
    let name = r.cstr()?;
    let q = r.cstr()?;
    let n = r.i16()?.max(0) as usize;
    let oids = (0..n).map(|_| r.u32()).collect::<Option<Vec<_>>>()?;
    Some((name, q, oids))
}

/// Re-encode a Parse message with a different query.
pub fn encode_parse(name: &str, query: &str, oids: &[u32]) -> Msg {
    let mut b = vec![];
    b.extend_from_slice(name.as_bytes());
    b.push(0);
    b.extend_from_slice(query.as_bytes());
    b.push(0);
    b.extend_from_slice(&(oids.len() as i16).to_be_bytes());
    for o in oids {
        b.extend_from_slice(&o.to_be_bytes());
    }
    Msg::tagged(b'P', b)
}

pub fn encode_query(query: &str) -> Msg {
    let mut b = query.as_bytes().to_vec();
    b.push(0);
    Msg::tagged(b'Q', b)
}

/// Bind: (portal, statement, raw parameter values with their format codes).
pub struct Bind {
    pub portal: String,
    pub statement: String,
    pub params: Vec<(Option<Vec<u8>>, i16)>,
}

pub fn bind_msg(body: &[u8]) -> Option<Bind> {
    let mut r = Rd::new(body);
    let portal = r.cstr()?;
    let statement = r.cstr()?;
    let nf = r.i16()?.max(0) as usize;
    let formats = (0..nf).map(|_| r.i16()).collect::<Option<Vec<_>>>()?;
    let np = r.i16()?.max(0) as usize;
    let mut params = vec![];
    for i in 0..np {
        let len = r.i32()?;
        let v = if len < 0 { None } else { Some(r.bytes(len as usize)?.to_vec()) };
        // One format code applies to all; none means text.
        let f = match formats.len() {
            0 => 0,
            1 => formats[0],
            _ => *formats.get(i)?,
        };
        params.push((v, f));
    }
    Some(Bind { portal, statement, params })
}

/// Decode a parameter by type oid and format (0 text, 1 binary).
pub fn param_value(v: &Option<Vec<u8>>, format: i16, oid: u32) -> Value {
    let Some(b) = v else { return Value::Null };
    if format == 0 {
        let s = String::from_utf8_lossy(b).into_owned();
        return match oid {
            20 | 21 | 23 if geo_contracts::value::valid_int_text(&s) => Value::Int(s),
            16 => Value::Bool(s == "t" || s == "true"),
            1700 if geo_contracts::value::valid_dec_text(&s) => Value::Dec(s),
            1700 if geo_contracts::value::valid_int_text(&s) => Value::Int(s),
            _ => Value::Str(s),
        };
    }
    match (oid, b.len()) {
        (21, 2) => Value::int(i16::from_be_bytes(b[..].try_into().unwrap()) as i128),
        (23, 4) => Value::int(i32::from_be_bytes(b[..].try_into().unwrap()) as i128),
        (20, 8) => Value::int(i64::from_be_bytes(b[..].try_into().unwrap()) as i128),
        (16, 1) => Value::Bool(b[0] != 0),
        (25 | 1043 | 1042 | 19, _) => Value::Str(String::from_utf8_lossy(b).into_owned()),
        (2950, 16) => {
            let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
            Value::Str(format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]))
        }
        (701, 8) => {
            let bits = u64::from_be_bytes(b[..].try_into().unwrap());
            if f64::from_bits(bits).is_nan() { Value::Bytes(b.clone()) } else { Value::F64(bits) }
        }
        // Unknown binary encodings (numeric, timestamps, arrays...) stay bytes.
        _ => Value::Bytes(b.clone()),
    }
}

/// ErrorResponse / NoticeResponse fields: (SQLSTATE, message).
pub fn error_fields(body: &[u8]) -> (String, String) {
    let (mut code, mut msg) = (String::new(), String::new());
    let mut r = Rd::new(body);
    while let Some(&t) = body.get(r.i) {
        if t == 0 {
            break;
        }
        r.i += 1;
        let v = r.cstr().unwrap_or_default();
        match t {
            b'C' => code = v,
            b'M' => msg = v,
            _ => {}
        }
    }
    (code, msg)
}

/// CommandComplete tag, e.g. "UPDATE 1" -> ("UPDATE", Some(1)); "INSERT 0 1" -> ("INSERT", Some(1)).
pub fn command_tag(body: &[u8]) -> (String, Option<i64>) {
    let s = Rd::new(body).cstr().unwrap_or_default();
    let mut parts = s.split_whitespace();
    let verb = parts.next().unwrap_or("").to_string();
    let rows = s.split_whitespace().last().and_then(|n| n.parse().ok()).filter(|_| s.contains(' '));
    (if verb == "START" { "BEGIN".into() } else { verb }, rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn startup() -> Vec<u8> {
        let mut b = PROTOCOL_V3.to_be_bytes().to_vec();
        b.extend_from_slice(b"user\0u\0\0");
        let mut m = ((b.len() + 4) as u32).to_be_bytes().to_vec();
        m.extend(b);
        m
    }

    #[test]
    fn frontend_startup_ssl_then_tagged() {
        let mut f = Framer::frontend();
        let mut ssl = 8u32.to_be_bytes().to_vec();
        ssl.extend_from_slice(&SSL_REQUEST.to_be_bytes());
        let m = f.push(&ssl);
        assert_eq!(m[0].startup_code(), Some(SSL_REQUEST));
        let mut rest = startup();
        rest.extend(encode_query("SELECT 1").raw);
        // Delivered in awkward chunks.
        let mut all = vec![];
        for c in rest.chunks(3) {
            all.extend(f.push(c));
        }
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].startup_code(), Some(PROTOCOL_V3));
        assert_eq!((all[1].tag, all[1].body.as_slice()), (b'Q', &b"SELECT 1\0"[..]));
    }

    #[test]
    fn parse_bind_roundtrip_and_values() {
        let p = encode_parse("s1", "UPDATE t SET a = $1 WHERE id = $2", &[23, 25]);
        let (n, q, o) = parse_msg(&p.body).unwrap();
        assert_eq!((n.as_str(), q.as_str(), o), ("s1", "UPDATE t SET a = $1 WHERE id = $2", vec![23, 25]));
        let mut b = b"\0s1\0".to_vec();
        b.extend_from_slice(&1i16.to_be_bytes());
        b.extend_from_slice(&1i16.to_be_bytes()); // all binary
        b.extend_from_slice(&2i16.to_be_bytes());
        b.extend_from_slice(&4i32.to_be_bytes());
        b.extend_from_slice(&(-5i32).to_be_bytes());
        b.extend_from_slice(&(-1i32).to_be_bytes()); // NULL
        let bind = bind_msg(&b).unwrap();
        assert_eq!(param_value(&bind.params[0].0, bind.params[0].1, 23), Value::int(-5));
        assert_eq!(param_value(&bind.params[1].0, bind.params[1].1, 25), Value::Null);
        assert_eq!(param_value(&Some(b"42".to_vec()), 0, 23), Value::Int("42".into()));
        assert_eq!(param_value(&Some(b"1.50".to_vec()), 0, 1700), Value::Dec("1.50".into()));
    }

    #[test]
    fn tags() {
        assert_eq!(command_tag(b"UPDATE 3\0"), ("UPDATE".into(), Some(3)));
        assert_eq!(command_tag(b"INSERT 0 1\0"), ("INSERT".into(), Some(1)));
        assert_eq!(command_tag(b"COMMIT\0"), ("COMMIT".into(), None));
        assert_eq!(command_tag(b"ROLLBACK\0"), ("ROLLBACK".into(), None));
    }
}
