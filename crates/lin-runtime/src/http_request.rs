//! Reading HTTP/1.x requests for `serve` from bytes as they arrive.
//!
//! A request is delivered only once all of it has arrived. Anything whose length two readers could
//! disagree about (a repeated or malformed `Content-Length`, a bare line feed, a folded header) is
//! refused, so that what a proxy saw as one request is never read here as two.

/// The most a request line and headers may take.
const MAX_HEAD_BYTES: usize = 1024 * 1024;

/// The largest request body accepted, if there is a limit.
pub(crate) const MAX_BODY_BYTES: Option<usize> = None;

pub(crate) struct ParsedRequest {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub http11: bool,
}

impl ParsedRequest {
    /// Whether the client expects the connection to stay open after the reply.
    pub(crate) fn keeps_alive(&self) -> bool {
        let asks = |wanted: &str| {
            self.headers
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
                .any(|(_, value)| value.split(',').any(|v| v.trim().eq_ignore_ascii_case(wanted)))
        };
        if self.http11 { !asks("close") } else { asks("keep-alive") }
    }
}

/// The status a request that cannot be served is answered with.
#[derive(Debug, PartialEq, Clone, Copy)]
pub(crate) struct Reject(pub u16);

/// The most a chunk's size line may take.
const MAX_CHUNK_LINE_BYTES: usize = 4096;

struct Head {
    request: ParsedRequest,
    body: Framing,
    /// The client is waiting to be told to send the body.
    expects_continue: bool,
}

/// How the end of the body is found.
enum Framing {
    Length(usize),
    Chunked { next: Chunk, body: Vec<u8>, trailer_bytes: usize },
}

/// The part of a chunked body expected next.
#[derive(Clone, Copy)]
enum Chunk {
    Size,
    Data(usize),
    DataEnd,
    Trailer,
}

pub(crate) struct RequestReader {
    buf: Vec<u8>,
    /// How far `buf` has been searched for the end of the head.
    searched: usize,
    head: Option<Head>,
    body_limit: Option<usize>,
}

impl RequestReader {
    pub(crate) fn new(body_limit: Option<usize>) -> Self {
        RequestReader { buf: Vec::new(), searched: 0, head: None, body_limit }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Whether part of a request has arrived.
    pub(crate) fn is_partial(&self) -> bool {
        self.head.is_some() || !self.buf.is_empty()
    }

    /// Whether the request line and headers of the request being read are still arriving.
    pub(crate) fn in_head(&self) -> bool {
        self.head.is_none()
    }

    /// Whether the client is to be told to send the body: true once, for a request that asked and
    /// is still incomplete.
    pub(crate) fn wants_continue(&mut self) -> bool {
        self.head.as_mut().is_some_and(|head| std::mem::take(&mut head.expects_continue))
    }

    /// The next request, if all of it has arrived.
    pub(crate) fn next_request(&mut self) -> Result<Option<ParsedRequest>, Reject> {
        if self.head.is_none() {
            let Some(end) = self.find_head_end()? else { return Ok(None) };
            let head = parse_head(&self.buf[..end])?;
            if matches!(head.body, Framing::Length(length) if self.body_limit.is_some_and(|limit| length > limit)) {
                return Err(Reject(413));
            }
            self.buf.drain(..end + 4);
            self.searched = 0;
            self.head = Some(head);
        }
        let Some(head) = self.head.as_mut() else { return Ok(None) };
        let body = match &mut head.body {
            Framing::Length(length) => {
                let length = *length;
                if self.buf.len() < length {
                    return Ok(None);
                }
                let body = String::from_utf8_lossy(&self.buf[..length]).into_owned();
                self.buf.drain(..length);
                body
            }
            Framing::Chunked { next, body, trailer_bytes } => {
                let (used, done) = decode_chunks(&self.buf, next, body, trailer_bytes, self.body_limit)?;
                self.buf.drain(..used);
                if !done {
                    return Ok(None);
                }
                String::from_utf8_lossy(body).into_owned()
            }
        };
        Ok(self.head.take().map(|head| ParsedRequest { body, ..head.request }))
    }

    /// The index of the blank line that ends the head.
    fn find_head_end(&mut self) -> Result<Option<usize>, Reject> {
        // One empty line before a request is ignored (RFC 9112 2.2).
        if self.searched == 0 && self.buf.starts_with(b"\r\n") {
            self.buf.drain(..2);
            if self.buf.starts_with(b"\r\n") {
                return Err(Reject(400));
            }
        }
        let mut at = self.searched;
        while at < self.buf.len() {
            if self.buf[at] == b'\n' {
                if at == 0 || self.buf[at - 1] != b'\r' {
                    return Err(Reject(400));
                }
                if at >= 3 && self.buf[at - 3..=at] == *b"\r\n\r\n" {
                    return Ok(Some(at - 3));
                }
            }
            at += 1;
        }
        self.searched = at;
        if self.buf.len() > MAX_HEAD_BYTES {
            return Err(Reject(431));
        }
        Ok(None)
    }
}

/// Move as much of a chunked body as has arrived from `buf` to `body`: the bytes used, and whether
/// the body is complete.
fn decode_chunks(
    buf: &[u8],
    next: &mut Chunk,
    body: &mut Vec<u8>,
    trailer_bytes: &mut usize,
    limit: Option<usize>,
) -> Result<(usize, bool), Reject> {
    let mut at = 0;
    loop {
        match *next {
            Chunk::Size => {
                let Some(line) = crlf_line(&buf[at..], MAX_CHUNK_LINE_BYTES)? else { return Ok((at, false)) };
                at += line.len() + 2;
                let size = chunk_size(line)?;
                let total = body.len().checked_add(size).ok_or(Reject(413))?;
                if limit.is_some_and(|limit| total > limit) {
                    return Err(Reject(413));
                }
                *next = if size == 0 { Chunk::Trailer } else { Chunk::Data(size) };
            }
            Chunk::Data(left) => {
                let take = left.min(buf.len() - at);
                body.extend_from_slice(&buf[at..at + take]);
                at += take;
                if take < left {
                    *next = Chunk::Data(left - take);
                    return Ok((at, false));
                }
                *next = Chunk::DataEnd;
            }
            Chunk::DataEnd => {
                let Some(end) = buf.get(at..at + 2) else { return Ok((at, false)) };
                if end != b"\r\n" {
                    return Err(Reject(400));
                }
                at += 2;
                *next = Chunk::Size;
            }
            Chunk::Trailer => {
                let Some(line) = crlf_line(&buf[at..], MAX_HEAD_BYTES - *trailer_bytes)? else { return Ok((at, false)) };
                at += line.len() + 2;
                if line.is_empty() {
                    return Ok((at, true));
                }
                *trailer_bytes += line.len() + 2;
                if *trailer_bytes >= MAX_HEAD_BYTES {
                    return Err(Reject(431));
                }
            }
        }
    }
}

/// The line `bytes` starts with, without its CR LF, if all of it has arrived.
fn crlf_line(bytes: &[u8], max: usize) -> Result<Option<&[u8]>, Reject> {
    match bytes.iter().take(max + 2).position(|&b| b == b'\n') {
        Some(end) if end > 0 && bytes[end - 1] == b'\r' => Ok(Some(&bytes[..end - 1])),
        Some(_) => Err(Reject(400)),
        None if bytes.len() > max => Err(Reject(400)),
        None => Ok(None),
    }
}

/// The length a chunk's size line gives: hexadecimal digits, then perhaps extensions after `;`.
fn chunk_size(line: &[u8]) -> Result<usize, Reject> {
    let digits = line.iter().position(|&b| b == b';').map_or(line, |end| &line[..end]);
    let digits = std::str::from_utf8(digits).map_err(|_| Reject(400))?.trim_end_matches([' ', '\t']);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) || line.contains(&b'\r') {
        return Err(Reject(400));
    }
    usize::from_str_radix(digits, 16).map_err(|_| Reject(413))
}

/// Parse the request line and headers: everything before the blank line.
fn parse_head(head: &[u8]) -> Result<Head, Reject> {
    if head.len() > MAX_HEAD_BYTES {
        return Err(Reject(431));
    }
    let bad = Reject(400);
    let head = std::str::from_utf8(head).map_err(|_| bad)?;
    let mut lines = head.split("\r\n");

    let request_line = lines.next().ok_or(bad)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or(bad)?.to_string();
    let target = parts.next().ok_or(bad)?;
    let http11 = parts.next() == Some("HTTP/1.1");
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };

    let mut headers: Vec<(String, String)> = Vec::new();
    let mut length = None;
    let mut chunked = false;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(bad)?;
        if !crate::http::is_http_token(name) || value.contains('\r') {
            return Err(bad);
        }
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("content-length") {
            if length.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad);
            }
            length = Some(value.parse::<usize>().map_err(|_| Reject(413))?);
        }
        if name.eq_ignore_ascii_case("transfer-encoding") {
            // HTTP/1.0 has no transfer codings, so the framing of such a request is in doubt.
            if chunked || !http11 {
                return Err(bad);
            }
            if !value.eq_ignore_ascii_case("chunked") {
                return Err(Reject(501));
            }
            chunked = true;
        }
        headers.push((name.to_string(), value.to_string()));
    }

    let body = match (chunked, length) {
        (true, Some(_)) => return Err(bad),
        (true, None) => Framing::Chunked { next: Chunk::Size, body: Vec::new(), trailer_bytes: 0 },
        (false, length) => Framing::Length(length.unwrap_or(0)),
    };
    let expects_continue = http11
        && headers.iter().any(|(name, value)| name.eq_ignore_ascii_case("expect") && value.eq_ignore_ascii_case("100-continue"));
    let request = ParsedRequest { method, path, query, headers, body: String::new(), http11 };
    Ok(Head { request, body, expects_continue })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every request in `raw` when it arrives `step` bytes at a time, then why reading stopped.
    fn read_in_pieces(raw: &[u8], step: usize, limit: Option<usize>) -> (Vec<ParsedRequest>, Option<Reject>, bool) {
        let mut reader = RequestReader::new(limit);
        let mut requests = Vec::new();
        for piece in raw.chunks(step) {
            reader.push(piece);
            loop {
                match reader.next_request() {
                    Ok(Some(request)) => requests.push(request),
                    Ok(None) => break,
                    Err(reject) => return (requests, Some(reject), false),
                }
            }
        }
        (requests, None, reader.is_partial())
    }

    fn only_request(raw: &[u8]) -> ParsedRequest {
        let (mut requests, reject, partial) = read_in_pieces(raw, raw.len(), None);
        assert_eq!((requests.len(), reject, partial), (1, None, false));
        requests.remove(0)
    }

    fn refused(raw: &[u8]) -> u16 {
        for step in [1, raw.len()] {
            let (requests, reject, _) = read_in_pieces(raw, step, None);
            assert!(requests.is_empty() && reject.is_some(), "{:?}", String::from_utf8_lossy(raw));
        }
        read_in_pieces(raw, raw.len(), None).1.unwrap().0
    }

    #[test]
    fn parses_a_request() {
        let r = only_request(b"GET /users/1?verbose=true HTTP/1.1\r\nHost: x\r\n\r\n");
        assert_eq!((r.method.as_str(), r.path.as_str(), r.query.as_str()), ("GET", "/users/1", "verbose=true"));
        assert_eq!(r.headers, vec![("Host".to_string(), "x".to_string())]);
        assert_eq!(only_request(b"\r\nPOST /api HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello").body, "hello");
    }

    #[test]
    fn requests_arriving_in_pieces_or_together_are_the_same_requests() {
        let raw = b"POST /a HTTP/1.1\r\nContent-Length: 3\r\n\r\nabcGET /b HTTP/1.1\r\n\r\n";
        for step in 1..=raw.len() {
            let (requests, reject, partial) = read_in_pieces(raw, step, None);
            assert_eq!((reject, partial), (None, false));
            let seen: Vec<_> = requests.iter().map(|r| (r.path.as_str(), r.body.as_str())).collect();
            assert_eq!(seen, vec![("/a", "abc"), ("/b", "")]);
        }
    }

    #[test]
    fn a_request_cut_short_is_not_delivered() {
        for raw in [&b"GET / HTTP/1.1\r\n"[..], b"POST / HTTP/1.1\r\nContent-Length: 50\r\n\r\nhalf"] {
            let (requests, reject, partial) = read_in_pieces(raw, raw.len(), None);
            assert!(requests.is_empty() && reject.is_none() && partial);
        }
    }

    #[test]
    fn requests_of_doubtful_length_are_refused() {
        for headers in [
            "Content-Length: 1\r\nContent-Length: 2",
            "Content-Length: 1\r\nContent-Length: 1",
            "Content-Length: 1, 1",
            "Content-Length: +1",
            "Content-Length: -1",
            "Content-Length:",
            "Content-Length : 1",
            "X: a\r\n folded",
            "X: a\nContent-Length: 1",
            "X: a\rContent-Length: 1",
            "no colon",
        ] {
            assert_eq!(refused(format!("POST / HTTP/1.1\r\n{headers}\r\n\r\nx").as_bytes()), 400, "{headers:?}");
        }
        assert_eq!(refused(b"GET / HTTP/1.1\n\n"), 400);
        assert_eq!(refused(b"\r\n\r\n"), 400);
        assert_eq!(refused(b"POST / HTTP/1.1\r\nContent-Length: 99999999999999999999\r\n\r\n"), 413);
    }

    #[test]
    fn a_chunked_body_is_decoded_however_it_arrives() {
        let raw = b"POST /a HTTP/1.1\r\nTransfer-Encoding: Chunked\r\n\r\n5;x=1\r\nhello\r\nA\r\n, chunked!\r\n0\r\nX-Sum: 1\r\n\r\nGET /b HTTP/1.1\r\n\r\n";
        for step in 1..=raw.len() {
            let (requests, reject, partial) = read_in_pieces(raw, step, None);
            assert_eq!((reject, partial), (None, false), "step {step}");
            let seen: Vec<_> = requests.iter().map(|r| (r.path.as_str(), r.body.as_str())).collect();
            assert_eq!(seen, vec![("/a", "hello, chunked!"), ("/b", "")]);
        }
    }

    #[test]
    fn doubtful_chunked_bodies_are_refused() {
        let post = |headers: &str, body: &str| format!("POST / HTTP/1.1\r\n{headers}\r\n\r\n{body}");
        let te = "Transfer-Encoding: chunked";
        for headers in [format!("{te}\r\nContent-Length: 5"), format!("Content-Length: 5\r\n{te}"), format!("{te}\r\n{te}")] {
            assert_eq!(refused(post(&headers, "0\r\n\r\n").as_bytes()), 400, "{headers:?}");
        }
        assert_eq!(refused(format!("POST / HTTP/1.0\r\n{te}\r\n\r\n0\r\n\r\n").as_bytes()), 400);
        for headers in ["Transfer-Encoding: gzip, chunked", "Transfer-Encoding: identity"] {
            assert_eq!(refused(post(headers, "").as_bytes()), 501);
        }
        for body in ["x\r\n", "+5\r\nhello\r\n", "0x5\r\n", "\r\n", "5\nhello\r\n", "5\r\nhelloo\r\n", "1\r\nab\r\n"] {
            assert_eq!(refused(post(te, body).as_bytes()), 400, "{body:?}");
        }
        assert_eq!(refused(post(te, "fffffffffffffffffffff\r\n").as_bytes()), 413);
        assert_eq!(refused(post(te, &"1".repeat(MAX_CHUNK_LINE_BYTES + 3)).as_bytes()), 400);
        let raw = post(te, "3\r\nabc\r\n3\r\ndef\r\n0\r\n\r\n");
        assert_eq!(read_in_pieces(raw.as_bytes(), 1, Some(5)).1, Some(Reject(413)));
        assert_eq!(read_in_pieces(raw.as_bytes(), 1, Some(6)).0.len(), 1);
    }

    #[test]
    fn limits() {
        let long = format!("GET / HTTP/1.1\r\nX: {}", "a".repeat(MAX_HEAD_BYTES));
        assert_eq!(read_in_pieces(long.as_bytes(), 4096, None).1, Some(Reject(431)));
        let raw = b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello";
        assert_eq!(read_in_pieces(raw, 1, Some(4)).1, Some(Reject(413)));
        assert_eq!(read_in_pieces(raw, 1, Some(5)).0.len(), 1);
        // A length that is promised and never sent costs nothing.
        let huge = format!("POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\nabc", usize::MAX);
        let (requests, reject, partial) = read_in_pieces(huge.as_bytes(), huge.len(), None);
        assert!(requests.is_empty() && reject.is_none() && partial);
    }
}
