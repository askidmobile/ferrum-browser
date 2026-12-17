//! HTTP/1.x response framing (RFC 9112). A body can be read progressively,
//! without waiting for a whole chunk or for the server to close the socket.
use crate::{HttpVersion, is_valid_header_name, is_valid_header_value, is_valid_reason_phrase};
use std::io::{self, BufRead, Read};
mod pool;
pub use pool::Http1Pool;

pub(crate) const MAX_FIELDS: usize = 1024;
pub(crate) const MAX_HEADER_BYTES: usize = 128 * 1024;
const MAX_LINE: usize = 16 * 1024;
const MAX_INFORMATIONAL: usize = 16;
pub(crate) type Fields = Vec<(String, String)>;

#[derive(Clone)]
pub(crate) struct Head {
    pub version: HttpVersion,
    pub status: u16,
    pub reason: String,
    pub fields: Fields,
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn incomplete() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "Incomplete HTTP response")
}

fn line(reader: &mut impl BufRead, max: usize) -> io::Result<String> {
    let mut data = Vec::new();
    let n = reader.take(max as u64 + 1).read_until(b'\n', &mut data)?;
    if n > max {
        return Err(invalid("HTTP line too long"));
    }
    if data.pop() != Some(b'\n') {
        return Err(incomplete());
    }
    if data.last() == Some(&b'\r') {
        data.pop();
    }
    let value = field_text(&data);
    if !is_valid_header_value(&value) {
        return Err(invalid("Invalid HTTP control character"));
    }
    Ok(value)
}

// Fetch uses ByteString values. Map each octet exactly once when a
// Rust string crosses the HTTP/1, HPACK or QPACK boundary. Generated
// non-ByteString fields retain their UTF-8 representation.
pub(crate) fn field_bytes(s: &str) -> std::borrow::Cow<'_, [u8]> {
    use std::borrow::Cow;
    if s.is_ascii() || s.chars().any(|c| c as u32 > 255) {
        Cow::Borrowed(s.as_bytes())
    } else {
        Cow::Owned(s.chars().map(|c| c as u8).collect())
    }
}
pub(crate) fn field_text(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}
fn read_fields(reader: &mut impl BufRead) -> io::Result<Fields> {
    let mut fields = Vec::new();
    let mut total = 0;
    loop {
        let field = line(reader, MAX_LINE)?;
        if field.is_empty() {
            return Ok(fields);
        }
        total += field.len() + 2;
        if fields.len() >= MAX_FIELDS || total > MAX_HEADER_BYTES {
            return Err(invalid("HTTP header limit exceeded"));
        }
        let (name, value) = field
            .split_once(':')
            .ok_or_else(|| invalid("Missing colon in HTTP field"))?;
        if !is_valid_header_name(name) {
            return Err(invalid("Invalid HTTP field name"));
        }
        fields.push((name.to_owned(), value.trim_matches([' ', '\t']).to_owned()));
    }
}

pub(crate) fn read_head(reader: &mut impl BufRead, upgrade: bool) -> io::Result<Head> {
    for _ in 0..=MAX_INFORMATIONAL {
        let status_line = line(reader, MAX_LINE)?;
        let mut parts = status_line.splitn(3, ' ');
        let version = match parts.next() {
            Some("HTTP/1.0") => HttpVersion::Http10,
            Some("HTTP/1.1") => HttpVersion::Http11,
            _ => return Err(invalid("Unknown HTTP response version")),
        };
        let code = parts.next().unwrap_or_default();
        let status = code
            .parse::<u16>()
            .map_err(|_| invalid("Malformed HTTP status"))?;
        if code.len() != 3 || !(100..600).contains(&status) {
            return Err(invalid("Invalid HTTP status code"));
        }
        let reason = parts.next().unwrap_or_default().to_owned();
        if !is_valid_reason_phrase(&reason) {
            return Err(invalid("Invalid HTTP status reason phrase"));
        }
        let fields = read_fields(reader)?;
        if status == 101 && (!upgrade || version != HttpVersion::Http11) {
            return Err(invalid("Unsolicited HTTP protocol switch"));
        }
        if status >= 200 || status == 101 {
            return Ok(Head {
                version,
                status,
                reason,
                fields,
            });
        }
    }
    Err(invalid("Too many informational HTTP responses"))
}

pub(crate) fn content_length(fields: &Fields) -> io::Result<Option<u64>> {
    let mut len = None;
    for (_, value) in fields
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
    {
        for s in value.split(',').map(|s| s.trim_matches([' ', '\t'])) {
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid("Invalid Content-Length"));
            }
            let number = s
                .parse::<u64>()
                .map_err(|_| invalid("Invalid Content-Length"))?;
            if len.is_some_and(|n| n != number) {
                return Err(invalid(
                    "Blocked conflicting duplicate Content-Length headers",
                ));
            }
            len = Some(number);
        }
    }
    Ok(len)
}

impl Head {
    pub fn bodyless(&self, method: &str) -> bool {
        method == "HEAD" || matches!(self.status, 100..=199 | 204 | 205 | 304)
    }

    fn framing(&self, method: &str) -> io::Result<Framing> {
        let len = content_length(&self.fields)?;
        let mut transfer = self
            .fields
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("transfer-encoding"));
        if let Some((_, val)) = transfer.next() {
            if self.version != HttpVersion::Http11
                || !val.eq_ignore_ascii_case("chunked")
                || transfer.next().is_some()
                || len.is_some()
            {
                return Err(invalid("Unsupported or ambiguous HTTP transfer framing"));
            }
            if !self.bodyless(method) {
                return Ok(Framing::Chunked {
                    remaining: 0,
                    first: true,
                });
            }
        }
        Ok(if self.bodyless(method) {
            Framing::Complete
        } else if let Some(bytes) = len {
            Framing::Sized(bytes)
        } else {
            Framing::UntilClose
        })
    }
}

enum Framing {
    UntilClose,
    Sized(u64),
    Chunked { remaining: u64, first: bool },
    Complete,
}

pub(crate) struct Body<R> {
    reader: R,
    framing: Framing,
    limit: u64,
}

impl<R: BufRead> Body<R> {
    pub fn new(reader: R, head: &Head, method: &str, limit: u64) -> io::Result<Self> {
        let framing = head.framing(method)?;
        if let Framing::Sized(bytes) = framing
            && bytes > limit
        {
            return Err(invalid("HTTP response Content-Length exceeds safety cap"));
        }
        Ok(Self {
            reader,
            framing,
            limit,
        })
    }

    /// Only a completely consumed, self-delimited response can hand its
    /// stream back to the pool. Close-delimited responses never qualify.
    pub(crate) fn complete_reader(self) -> Option<R> {
        matches!(self.framing, Framing::Sized(0) | Framing::Complete).then_some(self.reader)
    }
}

impl<R: BufRead> Read for Body<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let want = match &mut self.framing {
            Framing::Complete | Framing::Sized(0) => return Ok(0),
            Framing::UntilClose => self.limit.saturating_add(1),
            Framing::Sized(len) => *len,
            Framing::Chunked { remaining, first } => {
                if *remaining == 0 {
                    if !*first {
                        let mut crlf = [0; 2];
                        self.reader.read_exact(&mut crlf)?;
                        if crlf != *b"\r\n" {
                            return Err(invalid("Missing CRLF after HTTP chunk"));
                        }
                    }
                    *first = false;
                    let header = line(&mut self.reader, 1024)?;
                    let n = header
                        .split(';')
                        .next()
                        .unwrap_or_default()
                        .trim_end_matches([' ', '\t']);
                    if !n.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(invalid("Invalid HTTP chunk size"));
                    }
                    let size = u64::from_str_radix(n, 16)
                        .map_err(|_| invalid("Invalid HTTP chunk size"))?;
                    if size > self.limit {
                        return Err(invalid("Chunked HTTP body exceeded safety cap"));
                    }
                    if size == 0 {
                        // Trailer fields never replace the response's security or framing headers.
                        read_fields(&mut self.reader)?;
                        self.framing = Framing::Complete;
                        return Ok(0);
                    }
                    *remaining = size;
                }
                *remaining
            }
        };
        let cap = want.min(buf.len() as u64) as usize;
        let n = self.reader.read(&mut buf[..cap])?;
        if n == 0 && !matches!(self.framing, Framing::UntilClose) {
            return Err(incomplete());
        }
        self.limit = self
            .limit
            .checked_sub(n as u64)
            .ok_or_else(|| invalid("HTTP body too large"))?;
        match &mut self.framing {
            Framing::Chunked { remaining, .. } | Framing::Sized(remaining) => {
                *remaining -= n as u64
            }
            _ => {}
        }
        Ok(n)
    }
}
