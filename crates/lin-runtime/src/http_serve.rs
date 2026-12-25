//! The connection loop behind `serve`: one thread polls every connection, so that a client that is
//! slow to send or to read holds up only itself, and calls the handler for one request at a time.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use crate::http_request::{ParsedRequest, Reject, RequestReader, MAX_BODY_BYTES};

/// How long a new connection that has sent nothing is safe from being closed to make room.
const NEW_CONNECTION_GRACE: Duration = Duration::from_secs(1);

/// The most read from one connection before the others have their turn.
const READ_PER_TURN: usize = 256 * 1024;

pub(crate) struct Response {
    pub status: i32,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// Whether the connection is closed once this has been written.
    pub close: bool,
}

impl Response {
    pub(crate) fn plain(status: i32, body: &str) -> Response {
        Response { status, headers: Vec::new(), body: body.to_string(), close: false }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    /// How long a client has to send its request line and headers.
    pub head_timeout: Duration,
    /// How long a connection may go without sending or taking a byte.
    pub idle_timeout: Duration,
    /// How long what a refused client is still sending is read and discarded.
    pub drain_timeout: Duration,
    /// A request body must bring at least `body_window_bytes` in every `body_window`.
    pub body_window: Duration,
    pub body_window_bytes: usize,
    pub connections: usize,
}

impl Limits {
    pub(crate) fn standard() -> Limits {
        let mut files = libc::rlimit { rlim_cur: 1024, rlim_max: 1024 };
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut files) };
        Limits {
            head_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(30),
            drain_timeout: Duration::from_secs(2),
            // 1 KiB a second, averaged over 30 seconds.
            body_window: Duration::from_secs(30),
            body_window_bytes: 30 * 1024,
            // Half the descriptors are left for what the handler opens.
            connections: (files.rlim_cur / 2).clamp(16, 1024) as usize,
        }
    }
}

struct Connection {
    stream: TcpStream,
    reader: RequestReader,
    out: Vec<u8>,
    sent: usize,
    /// No further request is served: the connection ends once `out` is written.
    closing: bool,
    /// What the client is still sending is being discarded until this time.
    draining: Option<Instant>,
    /// The client has closed its side.
    eof: bool,
    /// A further request may already be in the reader.
    buffered: bool,
    /// A request has been answered on this connection.
    served: bool,
    last_progress: Instant,
    /// When the request being read began to arrive.
    started: Instant,
    /// While a body is arriving: when the present window began and the bytes it has brought.
    body_window: Option<Instant>,
    window_bytes: usize,
}

impl Connection {
    fn new(stream: TcpStream, now: Instant) -> Connection {
        Connection {
            stream,
            reader: RequestReader::new(MAX_BODY_BYTES),
            out: Vec::new(),
            sent: 0,
            closing: false,
            draining: None,
            eof: false,
            buffered: false,
            served: false,
            last_progress: now,
            started: now,
            body_window: None,
            window_bytes: 0,
        }
    }

    fn writing(&self) -> bool {
        self.sent < self.out.len()
    }

    /// Whether the connection may be closed to make room: it waits for a request none of which has
    /// arrived, and either has had one answered or has had time to send its first.
    fn expendable(&self, now: Instant) -> bool {
        let waiting = !self.writing() && !self.closing && !self.reader.is_partial();
        waiting && (self.served || now.duration_since(self.last_progress) >= NEW_CONNECTION_GRACE)
    }

    fn deadline(&self, limits: &Limits) -> Instant {
        if let Some(until) = self.draining {
            return until;
        }
        let idle = self.last_progress + limits.idle_timeout;
        if !self.writing() && self.reader.is_partial() && self.reader.in_head() {
            idle.min(self.started + limits.head_timeout)
        } else if let Some(began) = self.body_window {
            idle.min(began + limits.body_window)
        } else {
            idle
        }
    }

    /// Whether a body is arriving too slowly to be waited for.
    fn too_slow(&mut self, polled: Instant, limits: &Limits) -> bool {
        if self.closing || !self.reader.is_partial() || self.reader.in_head() {
            self.body_window = None;
            return false;
        }
        match self.body_window {
            Some(began) if polled < began + limits.body_window => false,
            Some(_) if self.window_bytes < limits.body_window_bytes => true,
            _ => {
                self.body_window = Some(polled);
                self.window_bytes = 0;
                false
            }
        }
    }

    /// Write as much of `out` as the client will take now. False ends the connection.
    fn flush(&mut self) -> bool {
        while self.writing() {
            match self.stream.write(&self.out[self.sent..]) {
                Ok(0) => return false,
                Ok(n) => {
                    self.sent += n;
                    self.last_progress = Instant::now();
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        self.out = Vec::new();
        self.sent = 0;
        true
    }

    fn queue(&mut self, bytes: Vec<u8>) {
        if self.writing() {
            self.out.extend_from_slice(&bytes);
        } else {
            self.out = bytes;
            self.sent = 0;
        }
        self.last_progress = Instant::now();
    }

    fn refuse(&mut self, status: i32) {
        let mut response = Response::plain(status, reason_phrase(status));
        response.close = true;
        self.queue(encode(&response, "", true, false));
        self.closing = true;
    }

    /// Read what has arrived. False ends the connection.
    fn receive(&mut self) -> bool {
        let mut chunk = [0u8; 16 * 1024];
        let mut total = 0;
        while total < READ_PER_TURN {
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    self.eof = true;
                    return true;
                }
                Ok(n) => {
                    total += n;
                    self.window_bytes = self.window_bytes.saturating_add(n);
                    self.last_progress = Instant::now();
                    if self.draining.is_none() {
                        if !self.reader.is_partial() {
                            self.started = self.last_progress;
                        }
                        self.reader.push(&chunk[..n]);
                    }
                    if n < chunk.len() {
                        return true;
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        true
    }

    /// Move the connection on after a `poll` that returned at `polled` reported `ready`. False ends
    /// it. Deadlines are judged at `polled`: time the handler has since spent on other connections
    /// is not this client's.
    fn turn(
        &mut self,
        ready: bool,
        polled: Instant,
        limits: &Limits,
        respond: &mut impl FnMut(&ParsedRequest) -> Response,
    ) -> bool {
        if self.writing() {
            // `poll` calls a socket writable only once much of its buffer is free, which a slow
            // reader can take longer than the idle timeout to manage, so try before giving up.
            if (ready || polled >= self.deadline(limits)) && !self.flush() {
                return false;
            }
        } else if ready && !self.eof && !self.receive() {
            return false;
        }
        if let Some(until) = self.draining {
            return !self.eof && Instant::now() < until;
        }
        if !self.writing() && !self.closing {
            match self.reader.next_request() {
                Ok(Some(request)) => {
                    let response = respond(&request);
                    let finished = self.eof && !self.reader.is_partial();
                    let keep = !finished && !response.close && request.keeps_alive() && !has_close(&response.headers);
                    self.queue(encode(&response, &request.method, request.http11, keep));
                    self.closing = !keep;
                    self.served = true;
                    self.started = self.last_progress;
                    self.buffered = keep && self.reader.is_partial();
                    self.body_window = None;
                    if !self.flush() {
                        return false;
                    }
                }
                Ok(None) => {
                    self.buffered = false;
                    if self.eof {
                        if !self.reader.is_partial() {
                            return false;
                        }
                        self.refuse(400);
                    } else if self.reader.wants_continue() {
                        self.queue(b"HTTP/1.1 100 Continue\r\n\r\n".to_vec());
                    }
                    if !self.flush() {
                        return false;
                    }
                }
                Err(Reject(status)) => {
                    self.refuse(status.into());
                    if !self.flush() {
                        return false;
                    }
                }
            }
        }
        if !self.writing() && self.closing {
            // Closing with input unread would reset the connection and could lose the reply.
            if self.eof || !self.reader.is_partial() {
                return false;
            }
            let _ = self.stream.shutdown(Shutdown::Write);
            self.reader = RequestReader::new(MAX_BODY_BYTES);
            self.draining = Some(Instant::now() + limits.drain_timeout);
            return true;
        }
        if !self.too_slow(polled, limits) && polled < self.deadline(limits) {
            return true;
        }
        if self.writing() || self.closing || !self.reader.is_partial() {
            return false;
        }
        self.refuse(408);
        self.flush() && self.writing()
    }
}

/// Serve the connections `listener` accepts, for ever.
pub(crate) fn serve_connections(listener: TcpListener, limits: Limits, mut respond: impl FnMut(&ParsedRequest) -> Response) {
    let _ = listener.set_nonblocking(true);
    let mut connections: Vec<Connection> = Vec::new();
    let mut polled: Vec<libc::pollfd> = Vec::new();
    let mut accept_after = Instant::now();
    loop {
        let now = Instant::now();
        let full = connections.len() >= limits.connections && !connections.iter().any(|c| c.expendable(now));
        if full {
            accept_after = accept_after.max(now + Duration::from_millis(100));
        }
        let accepting = !full && now >= accept_after;

        polled.clear();
        let events = if accepting { libc::POLLIN } else { 0 };
        polled.push(libc::pollfd { fd: listener.as_raw_fd(), events, revents: 0 });
        let mut wake = (accept_after > now).then_some(accept_after);
        for connection in &connections {
            let events = if connection.writing() { libc::POLLOUT } else if connection.eof { 0 } else { libc::POLLIN };
            polled.push(libc::pollfd { fd: connection.stream.as_raw_fd(), events, revents: 0 });
            let due = if connection.buffered && !connection.writing() { now } else { connection.deadline(&limits) };
            wake = Some(wake.map_or(due, |wake| wake.min(due)));
        }
        let wait = wake.map_or(-1, |wake| wake.saturating_duration_since(now).as_micros().div_ceil(1000) as libc::c_int);
        if unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, wait) } < 0 {
            continue;
        }

        let polled_at = Instant::now();
        let mut ready = polled[1..].iter().map(|p| p.revents != 0);
        connections.retain_mut(|connection| {
            let ready = ready.next().unwrap_or(false);
            connection.turn(ready, polled_at, &limits, &mut respond)
        });

        if polled[0].revents != 0 {
            loop {
                if connections.len() >= limits.connections {
                    // The connection that has waited longest for its next request makes room.
                    let oldest = connections
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| c.expendable(polled_at))
                        .min_by_key(|(_, c)| c.last_progress)
                        .map(|(at, _)| at);
                    let Some(oldest) = oldest else { break };
                    connections.swap_remove(oldest);
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        if stream.set_nonblocking(true).is_ok() {
                            let _ = stream.set_nodelay(true);
                            let mut connection = Connection::new(stream, Instant::now());
                            if connection.turn(true, Instant::now(), &limits, &mut respond) {
                                connections.push(connection);
                            }
                        }
                        if connections.len() >= limits.connections {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(_) => {
                        // Out of descriptors, or similar: try again shortly rather than spin.
                        accept_after = Instant::now() + Duration::from_millis(100);
                        break;
                    }
                }
            }
        }
    }
}

fn has_close(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .any(|(name, value)| name.eq_ignore_ascii_case("connection") && value.split(',').any(|v| v.trim().eq_ignore_ascii_case("close")))
}

/// The bytes of `response` as the answer to a `method` request. The framing headers are written
/// here, whatever the response says, so that the client can tell where the next one starts.
fn encode(response: &Response, method: &str, http11: bool, keep: bool) -> Vec<u8> {
    let status = response.status;
    let head = method == "HEAD";
    let bodiless = status == 204 || status == 304;
    let mut out = format!("HTTP/1.1 {} {}\r\n", status, reason_phrase(status));
    let mut given_length = None;
    for (name, value) in &response.headers {
        if name.eq_ignore_ascii_case("content-length") {
            given_length = Some(value);
        } else if !name.eq_ignore_ascii_case("transfer-encoding") && !name.eq_ignore_ascii_case("connection") {
            out.push_str(&format!("{}: {}\r\n", name, value));
        }
    }
    match given_length {
        // A handler may answer HEAD with the length alone.
        Some(length) if (head && response.body.is_empty()) || status == 304 => {
            out.push_str(&format!("Content-Length: {}\r\n", length));
        }
        _ if !bodiless => out.push_str(&format!("Content-Length: {}\r\n", response.body.len())),
        _ => {}
    }
    if !keep {
        out.push_str("Connection: close\r\n");
    } else if !http11 {
        out.push_str("Connection: keep-alive\r\n");
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    if !head && !bodiless {
        bytes.extend_from_slice(response.body.as_bytes());
    }
    bytes
}

fn reason_phrase(status: i32) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Content Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIG: usize = 32 << 20;
    /// More than the socket buffers of a client that reads nothing hold, so writing it blocks.
    const LARGE: usize = 8 << 20;

    fn listening(connections: usize) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let limits = Limits {
            head_timeout: Duration::from_millis(400),
            idle_timeout: Duration::from_millis(800),
            drain_timeout: Duration::from_millis(200),
            body_window: Duration::from_millis(1000),
            body_window_bytes: 5,
            connections,
        };
        std::thread::spawn(move || {
            serve_connections(listener, limits, |request| match request.path.as_str() {
                "/big" => Response::plain(200, &"x".repeat(BIG)),
                "/large" => Response::plain(200, &"x".repeat(LARGE)),
                "/slow" => {
                    std::thread::sleep(Duration::from_millis(1200));
                    Response::plain(200, "GET /slow []")
                }
                "/close" => Response { headers: vec![("Connection".into(), "close".into())], ..Response::plain(200, "bye") },
                "/none" => Response::plain(204, "ignored"),
                "/length" => Response { headers: vec![("Content-Length".into(), "7".into())], ..Response::plain(200, "") },
                "/lie" => Response { headers: vec![("Content-Length".into(), "1".into())], ..Response::plain(200, "four") },
                _ => Response::plain(200, &format!("{} {} [{}]", request.method, request.path, request.body)),
            })
        });
        address
    }

    struct Client(TcpStream);

    impl Client {
        fn to(address: std::net::SocketAddr) -> Client {
            let stream = TcpStream::connect(address).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            Client(stream)
        }

        fn send(&mut self, bytes: &str) -> &mut Client {
            self.0.write_all(bytes.as_bytes()).unwrap();
            self
        }

        /// Read exactly as many bytes as `expected` and compare them.
        fn expect(&mut self, expected: &str) {
            let mut got = vec![0; expected.len()];
            let mut at = 0;
            while at < got.len() {
                match self.0.read(&mut got[at..]).unwrap() {
                    0 => break,
                    n => at += n,
                }
            }
            assert_eq!(String::from_utf8_lossy(&got[..at]), expected);
        }

        fn rest(&mut self) -> String {
            let mut rest = String::new();
            self.0.read_to_string(&mut rest).unwrap();
            rest
        }
    }

    fn ok(body: &str) -> String {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
    }

    #[test]
    fn a_connection_serves_request_after_request() {
        let mut client = Client::to(listening(8));
        client.send("GET /a HTTP/1.1\r\n\r\n").expect(&ok("GET /a []"));
        client.send("POST /b HTTP/1.1\r\nContent-Length: 2\r\n\r\nhi").expect(&ok("POST /b [hi]"));
        // Sent together: answered in order.
        client
            .send("GET /c HTTP/1.1\r\n\r\nGET /d HTTP/1.1\r\n\r\nGET /e HTTP/1.1\r\nConnection: close\r\n\r\n")
            .expect(&format!("{}{}", ok("GET /c []"), ok("GET /d []")));
        assert_eq!(client.rest(), "HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nGET /e []");
    }

    #[test]
    fn http_1_0_closes_unless_it_asks_to_stay() {
        let address = listening(8);
        let reply = Client::to(address).send("GET /a HTTP/1.0\r\n\r\n").rest();
        assert!(reply.contains("Connection: close\r\n") && reply.ends_with("GET /a []"), "{reply}");
        let mut client = Client::to(address);
        let kept = "HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: keep-alive\r\n\r\nGET /a []";
        client.send("GET /a HTTP/1.0\r\nConnection: Keep-Alive\r\n\r\n").expect(kept);
        client.send("GET /a HTTP/1.0\r\nConnection: Keep-Alive\r\n\r\n").expect(kept);
    }

    #[test]
    fn the_response_is_framed_by_the_server() {
        let mut client = Client::to(listening(8));
        client.send("HEAD /a HTTP/1.1\r\n\r\n").expect("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n");
        client.send("HEAD /length HTTP/1.1\r\n\r\n").expect("HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n");
        client.send("GET /none HTTP/1.1\r\n\r\n").expect("HTTP/1.1 204 No Content\r\n\r\n");
        client.send("GET /lie HTTP/1.1\r\n\r\n").expect(&ok("four"));
        client.send("GET /close HTTP/1.1\r\n\r\n");
        assert_eq!(client.rest(), "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nbye");
    }

    #[test]
    fn a_body_is_asked_for_when_the_client_waits_to_be_asked() {
        let mut client = Client::to(listening(8));
        client.send("POST /a HTTP/1.1\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\n");
        client.expect("HTTP/1.1 100 Continue\r\n\r\n");
        client.send("hi").expect(&ok("POST /a [hi]"));
    }

    #[test]
    fn a_client_slow_to_send_or_to_read_holds_up_only_itself() {
        let address = listening(8);
        let mut half = Client::to(address);
        half.send("GET /a HT");
        let mut body = Client::to(address);
        body.send("POST /a HTTP/1.1\r\nContent-Length: 5\r\n\r\nab");
        let mut unread = Client::to(address);
        unread.send("GET /big HTTP/1.1\r\n\r\n");
        let _silent = Client::to(address);
        unread.0.peek(&mut [0]).unwrap();
        let begun = Instant::now();
        Client::to(address).send("GET /b HTTP/1.1\r\n\r\n").expect(&ok("GET /b []"));
        assert!(begun.elapsed() < Duration::from_millis(300));
        unread.expect(&format!("HTTP/1.1 200 OK\r\nContent-Length: {BIG}\r\n\r\n{}", "x".repeat(BIG)));
    }

    /// It takes something well within every idle timeout, but too little for `poll` to call the
    /// socket writable.
    #[test]
    fn a_slow_reader_is_not_cut_off() {
        let mut client = Client::to(listening(8));
        client.send("GET /large HTTP/1.1\r\nConnection: close\r\n\r\n");
        let mut chunk = vec![0; 128 * 1024];
        let mut read = 0;
        for _ in 0..16 {
            std::thread::sleep(Duration::from_millis(200));
            client.0.read_exact(&mut chunk).unwrap();
            read += chunk.len();
        }
        read += client.rest().len();
        assert!(read > LARGE, "{read}");
    }

    #[test]
    fn a_late_request_is_timed_out_and_a_steady_body_is_not() {
        let address = listening(8);
        let mut dripped = Client::to(address);
        dripped.send("GET /a HTTP/1.1\r\nX: ");
        let mut steady = Client::to(address);
        steady.send("POST /a HTTP/1.1\r\nContent-Length: 14\r\n\r\n");
        let mut stalled = Client::to(address);
        stalled.send("POST /a HTTP/1.1\r\nContent-Length: 5\r\n\r\nab");
        for _ in 0..14 {
            std::thread::sleep(Duration::from_millis(100));
            let _ = dripped.0.write_all(b"a");
            steady.send("b");
        }
        steady.expect(&ok(&format!("POST /a [{}]", "b".repeat(14))));
        for client in [&mut dripped, &mut stalled] {
            client.expect("HTTP/1.1 408 Request Timeout\r\n");
        }
        // An idle connection is closed without a word.
        assert_eq!(Client::to(address).rest(), "");
    }

    /// Each byte arrives well within the idle timeout, but too few of them.
    #[test]
    fn a_dripped_body_is_dropped() {
        let address = listening(8);
        let mut dripped = Client::to(address);
        dripped.send("POST /a HTTP/1.1\r\nContent-Length: 1000\r\n\r\n");
        let begun = Instant::now();
        let mut writer = dripped.0.try_clone().unwrap();
        let dripping = std::thread::spawn(move || {
            while begun.elapsed() < Duration::from_secs(6) && writer.write_all(b"b").is_ok() {
                std::thread::sleep(Duration::from_millis(400));
            }
        });
        dripped.expect("HTTP/1.1 408 Request Timeout\r\n");
        assert!(begun.elapsed() < Duration::from_secs(4));
        let _ = dripped.0.shutdown(Shutdown::Both);
        dripping.join().unwrap();
    }

    #[test]
    fn a_refusal_reaches_a_client_that_is_still_sending() {
        let address = listening(8);
        let mut client = Client::to(address);
        client.send(&format!("GET /a HTTP/1.1\n\n{}", "z".repeat(100_000)));
        let reply = client.rest();
        assert!(reply.starts_with("HTTP/1.1 400 Bad Request\r\n") && reply.contains("Connection: close"), "{reply}");
        // Cut short by a client that then waits for the answer.
        let mut client = Client::to(address);
        client.send("POST /a HTTP/1.1\r\nContent-Length: 9\r\n\r\nab");
        client.0.shutdown(Shutdown::Write).unwrap();
        assert!(client.rest().starts_with("HTTP/1.1 400"));
    }

    #[test]
    fn clients_that_vanish_are_dropped() {
        let address = listening(8);
        for _ in 0..50 {
            Client::to(address).send("GET /large HTTP/1.1\r\n\r\n");
            Client::to(address).send("GET /a HT");
        }
        Client::to(address).send("GET /b HTTP/1.1\r\n\r\n").expect(&ok("GET /b []"));
    }

    #[test]
    fn time_the_handler_takes_is_not_counted_against_other_clients() {
        let address = listening(8);
        let mut kept = Client::to(address);
        kept.send("GET /a HTTP/1.1\r\n\r\n").expect(&ok("GET /a []"));
        let mut slow = Client::to(address);
        slow.send("GET /slow HTTP/1.1\r\n\r\n");
        std::thread::sleep(Duration::from_millis(100));
        kept.send("GET /b HTTP/1.1\r\n\r\n");
        slow.expect(&ok("GET /slow []"));
        kept.expect(&ok("GET /b []"));
    }

    #[test]
    fn requests_sent_before_the_client_closes_its_side_are_all_answered() {
        let mut client = Client::to(listening(8));
        client.send("GET /a HTTP/1.1\r\n\r\nGET /b HTTP/1.1\r\n\r\n");
        client.0.shutdown(Shutdown::Write).unwrap();
        let begun = Instant::now();
        let rest = client.rest();
        assert!(rest.contains("GET /a []") && rest.ends_with("GET /b []"), "{rest}");
        assert!(begun.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn idle_connections_make_room_when_there_are_too_many() {
        let address = listening(2);
        let mut kept: Vec<Client> = Vec::new();
        for _ in 0..6 {
            let mut client = Client::to(address);
            client.send("GET /a HTTP/1.1\r\n\r\n").expect(&ok("GET /a []"));
            kept.push(client);
        }
        assert_eq!(kept[0].rest(), "");
    }
}
