//! The small amount of networking `stewdio serve` needs: MessagePack, HTTP/1.1 and WebSocket framing.
use std::io::{self, Read, Write};
use std::net::TcpStream;

use crate::hjson::Value;

const MAX_HEADER: usize = 16 * 1024;
const MAX_BODY: usize = 32 * 1024 * 1024;
const MAX_DEPTH: usize = 64;

// ------------------------------------------------------------ MessagePack

fn put_len(out: &mut Vec<u8>, n: usize, fix: Option<(u8, usize)>, m8: Option<u8>, m16: u8, m32: u8) {
    match (fix, m8) {
        (Some((base, max)), _) if n <= max => out.push(base | n as u8),
        (_, Some(m)) if n <= 0xff => out.extend([m, n as u8]),
        _ if n <= 0xffff => {
            out.push(m16);
            out.extend((n as u16).to_be_bytes());
        }
        _ => {
            out.push(m32);
            out.extend((n as u32).to_be_bytes());
        }
    }
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_len(out, s.len(), Some((0xa0, 31)), Some(0xd9), 0xda, 0xdb);
    out.extend_from_slice(s.as_bytes());
}

fn put(out: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Null => out.push(0xc0),
        Value::Bool(b) => out.push(if *b { 0xc3 } else { 0xc2 }),
        Value::Number(n) => match n.parse::<i64>() {
            Ok(i) if (0..=127).contains(&i) => out.push(i as u8),
            Ok(i) if (-32..0).contains(&i) => out.push(i as i8 as u8),
            Ok(i) => {
                out.push(0xd3);
                out.extend(i.to_be_bytes());
            }
            Err(_) => {
                out.push(0xcb);
                out.extend(n.parse::<f64>().unwrap_or(0.0).to_be_bytes());
            }
        },
        Value::Str(s) => put_str(out, s),
        Value::Array(a) => {
            put_len(out, a.len(), Some((0x90, 15)), None, 0xdc, 0xdd);
            a.iter().for_each(|x| put(out, x));
        }
        Value::Object(o) => {
            put_len(out, o.len(), Some((0x80, 15)), None, 0xde, 0xdf);
            for (k, x) in o {
                put_str(out, k);
                put(out, x);
            }
        }
    }
}

pub fn encode(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    put(&mut out, v);
    out
}

struct Dec<'a> {
    d: &'a [u8],
}

impl<'a> Dec<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.d.len() {
            return None;
        }
        let (a, b) = self.d.split_at(n);
        self.d = b;
        Some(a)
    }

    fn uint(&mut self, n: usize) -> Option<u64> {
        Some(self.take(n)?.iter().fold(0, |acc, b| (acc << 8) | *b as u64))
    }

    fn text(&mut self, n: usize) -> Option<Value> {
        Some(Value::Str(String::from_utf8_lossy(self.take(n)?).into_owned()))
    }

    fn array(&mut self, n: usize, depth: usize) -> Option<Value> {
        let mut a = Vec::new();
        for _ in 0..n {
            a.push(self.value(depth + 1)?);
        }
        Some(Value::Array(a))
    }

    fn map(&mut self, n: usize, depth: usize) -> Option<Value> {
        let mut o = Vec::new();
        for _ in 0..n {
            let k = match self.value(depth + 1)? {
                Value::Str(s) | Value::Number(s) => s,
                _ => return None,
            };
            o.push((k, self.value(depth + 1)?));
        }
        Some(Value::Object(o))
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        let num = |s: String| Some(Value::Number(s));
        let m = self.take(1)?[0];
        match m {
            0x00..=0x7f => num(m.to_string()),
            0xe0..=0xff => num((m as i8).to_string()),
            0x80..=0x8f => self.map((m & 15) as usize, depth),
            0x90..=0x9f => self.array((m & 15) as usize, depth),
            0xa0..=0xbf => self.text((m & 31) as usize),
            0xc0 => Some(Value::Null),
            0xc2 => Some(Value::Bool(false)),
            0xc3 => Some(Value::Bool(true)),
            0xc4..=0xc6 => {
                let n = self.uint(1 << (m - 0xc4))? as usize;
                self.text(n)
            }
            0xca => num(f32::from_bits(self.uint(4)? as u32).to_string()),
            0xcb => num(f64::from_bits(self.uint(8)?).to_string()),
            0xcc..=0xcf => num(self.uint(1 << (m - 0xcc))?.to_string()),
            0xd0 => num((self.uint(1)? as u8 as i8).to_string()),
            0xd1 => num((self.uint(2)? as u16 as i16).to_string()),
            0xd2 => num((self.uint(4)? as u32 as i32).to_string()),
            0xd3 => num((self.uint(8)? as i64).to_string()),
            0xd9..=0xdb => {
                let n = self.uint(1 << (m - 0xd9))? as usize;
                self.text(n)
            }
            0xdc | 0xdd => {
                let n = self.uint(if m == 0xdc { 2 } else { 4 })? as usize;
                self.array(n, depth)
            }
            0xde | 0xdf => {
                let n = self.uint(if m == 0xde { 2 } else { 4 })? as usize;
                self.map(n, depth)
            }
            _ => None,
        }
    }
}

pub fn decode(data: &[u8]) -> Option<Value> {
    Dec { d: data }.value(0)
}

// ------------------------------------------------------------------- HTTP

pub struct Request {
    pub method: String,
    pub path: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

pub fn read_request(s: &mut TcpStream) -> io::Result<Request> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p;
        }
        if buf.len() > MAX_HEADER {
            return Err(bad("headers too large"));
        }
        let n = s.read(&mut chunk)?;
        if n == 0 {
            return Err(bad("connection closed"));
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let method = first.next().unwrap_or("").to_string();
    let path = first.next().unwrap_or("").to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let mut req = Request { method, path, headers, body: buf[head_end + 4..].to_vec() };
    if req.header("transfer-encoding").is_some() {
        return Err(bad("chunked requests are not supported"));
    }
    let len: usize = match req.header("content-length") {
        Some(v) => v.parse().map_err(|_| bad("bad content-length"))?,
        None => 0,
    };
    if len > MAX_BODY {
        return Err(bad("body too large"));
    }
    while req.body.len() < len {
        let n = s.read(&mut chunk)?;
        if n == 0 {
            return Err(bad("connection closed"));
        }
        req.body.extend_from_slice(&chunk[..n]);
    }
    req.body.truncate(len);
    Ok(req)
}

pub fn respond(s: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) -> io::Result<()> {
    write!(
        s,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    s.write_all(body)?;
    s.flush()
}

// -------------------------------------------------------------- WebSocket

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend((data.len() as u64 * 8).to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, c) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

pub fn accept_key(key: &str) -> String {
    crate::util::base64_encode(&sha1(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()))
}

pub const WS_BINARY: u8 = 2;
pub const WS_CLOSE: u8 = 8;
pub const WS_PING: u8 = 9;
pub const WS_PONG: u8 = 10;

pub fn write_frame(s: &mut impl Write, opcode: u8, data: &[u8]) -> io::Result<()> {
    let mut f = vec![0x80 | opcode];
    match data.len() {
        n if n < 126 => f.push(n as u8),
        n if n <= 0xffff => {
            f.push(126);
            f.extend((n as u16).to_be_bytes());
        }
        n => {
            f.push(127);
            f.extend((n as u64).to_be_bytes());
        }
    }
    f.extend_from_slice(data);
    s.write_all(&f)?;
    s.flush()
}

/// Read one client frame (clients always mask). Returns (opcode, payload).
pub fn read_frame(s: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut h = [0u8; 2];
    s.read_exact(&mut h)?;
    let mut len = (h[1] & 0x7f) as u64;
    if len == 126 {
        let mut b = [0u8; 2];
        s.read_exact(&mut b)?;
        len = u16::from_be_bytes(b) as u64;
    } else if len == 127 {
        let mut b = [0u8; 8];
        s.read_exact(&mut b)?;
        len = u64::from_be_bytes(b);
    }
    if len > MAX_HEADER as u64 {
        return Err(bad("frame too large"));
    }
    let mut mask = [0u8; 4];
    if h[1] & 0x80 != 0 {
        s.read_exact(&mut mask)?;
    }
    let mut data = vec![0u8; len as usize];
    s.read_exact(&mut data)?;
    for (i, b) in data.iter_mut().enumerate() {
        *b ^= mask[i % 4];
    }
    Ok((h[0] & 0x0f, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_accept_key_matches_rfc6455_example() {
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn msgpack_round_trips() {
        let v = crate::hjson::parse(r#"{"a":[1,-5,300,1.5,true,null],"long":"0123456789012345678901234567890123456789"}"#).unwrap();
        let back = decode(&encode(&v)).unwrap();
        assert_eq!(crate::hjson::to_json_string(&back), crate::hjson::to_json_string(&v));
        assert!(decode(&[0xdc, 0xff]).is_none());
    }
}
