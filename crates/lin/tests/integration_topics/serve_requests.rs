use super::*;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

const PROGRAM: &str = r#"import { serve, text, redirect, HttpRequest, HttpResponse } from "std/http"
import { exit } from "std/io"

val handler = (req: HttpRequest): HttpResponse =>
  if req["path"] == "/stop" then exit(0)
  if req["path"] == "/redirect" then
    return redirect(req["body"])
  if req["path"] == "/name" then
    val headers: { String: String } = {}
    headers[req["body"]] = "x"
    return { "status": 200, "headers": headers, "body": "" }
  if req["path"] == "/fault" then
    val none: Int32[] = []
    return text(200, "${none[3]}")
  return text(200, "${req["method"]} [${req["body"]}]")

handler.serve({PORT})
"#;

/// A compiled server running `PROGRAM`. `stop` ends it with `exit(0)`, so that a sanitized build
/// reports what it leaked.
struct Server {
    child: Option<std::process::Child>,
    port: u16,
    bin: PathBuf,
}

impl Server {
    fn start(tag: &str) -> Server {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let src = scratch(&format!("serve_requests_{tag}.lin"));
        let bin = scratch(&format!("serve_requests_{tag}"));
        fs::write(&src, PROGRAM.replace("{PORT}", &port.to_string())).unwrap();
        let compile = lin_cmd()
            .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .current_dir(workspace_root())
            .output()
            .expect("failed to invoke lin");
        let _ = fs::remove_file(&src);
        assert!(compile.status.success(), "compile failed: {}", String::from_utf8_lossy(&compile.stderr));
        let child = Command::new(&bin).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        Server { child: Some(child), port, bin }
    }

    fn connect(&self) -> TcpStream {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match TcpStream::connect(("127.0.0.1", self.port)) {
                Ok(stream) => {
                    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
                    return stream;
                }
                Err(e) => assert!(Instant::now() < deadline, "server never came up: {e}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The reply to the next request on `stream`, which stays open.
    fn reply(stream: &mut TcpStream) -> String {
        let mut reply = Vec::new();
        let mut byte = [0u8];
        while !reply.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).expect("the server closed the connection");
            reply.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&reply).to_ascii_lowercase();
        let length = head.lines().find_map(|l| l.strip_prefix("content-length: ")).map_or(0, |n| n.parse().unwrap());
        let mut body = vec![0; length];
        stream.read_exact(&mut body).unwrap();
        reply.extend(body);
        String::from_utf8_lossy(&reply).into_owned()
    }

    /// Sends `raw`, closes the sending side and returns everything the server answers.
    fn send(&self, raw: &str) -> String {
        let mut stream = self.connect();
        stream.write_all(raw.as_bytes()).unwrap();
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    }

    fn stop(mut self) {
        self.connect().write_all(b"GET /stop HTTP/1.1\r\n\r\n").unwrap();
        let out = self.child.take().unwrap().wait_with_output().unwrap();
        assert!(out.status.success(), "server failed ({}): {}", out.status, String::from_utf8_lossy(&out.stderr));
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_file(&self.bin);
    }
}

fn post(path: &str, body: &str) -> String {
    format!("POST {path} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len())
}

#[test]
fn test_serve_does_not_write_a_header_that_holds_a_line_break() {
    let server = Server::start("headers");
    let ok = server.send(&post("/redirect", "/next"));
    assert!(ok.starts_with("HTTP/1.1 302") && ok.contains("Location: /next\r\n"), "{ok}");
    for value in ["/x\r\nSet-Cookie: a=1", "/x\nSet-Cookie: a=1", "/x\rSet-Cookie: a=1", "/x\0"] {
        let reply = server.send(&post("/redirect", value));
        assert!(reply.starts_with("HTTP/1.1 500") && !reply.contains("Set-Cookie"), "{reply:?}");
    }
    for name in ["X\r\nSet-Cookie", "X: y", ""] {
        let reply = server.send(&post("/name", name));
        assert!(reply.starts_with("HTTP/1.1 500") && !reply.contains("Set-Cookie"), "{reply:?}");
    }
    server.stop();
}

/// The handler answers with the body it was given, so a request delivered short would show.
#[test]
fn test_serve_delivers_only_whole_requests() {
    let server = Server::start("whole");
    let cut = server.send("POST / HTTP/1.1\r\nContent-Length: 50\r\n\r\nhalf");
    assert!(cut.starts_with("HTTP/1.1 400") && !cut.contains("half"), "{cut}");
    for head in [
        "Content-Length: 1\r\nContent-Length: 4",
        "Content-Length: nine",
        "X: a\nContent-Length: 4",
    ] {
        let reply = server.send(&format!("POST / HTTP/1.1\r\n{head}\r\n\r\nbody"));
        assert!(reply.starts_with("HTTP/1.1 400"), "{head:?}: {reply}");
    }
    let huge = server.send(&format!("POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\nabc", u64::MAX));
    assert!(huge.starts_with("HTTP/1.1 400") && !huge.contains("abc"), "{huge}");
    let whole = server.send(&post("/", "body"));
    assert!(whole.ends_with("POST [body]"), "{whole}");
    server.stop();
}

#[test]
fn test_serve_decodes_a_chunked_body() {
    let server = Server::start("chunked");
    let head = "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n";
    let reply = server.send(&format!("{head}\r\n5\r\nhello\r\n6\r\n there\r\n0\r\n\r\n"));
    assert!(reply.ends_with("POST [hello there]"), "{reply}");
    let both = server.send(&format!("{head}Content-Length: 4\r\n\r\n0\r\n\r\n"));
    assert!(both.starts_with("HTTP/1.1 400"), "{both}");
    let cut = server.send(&format!("{head}\r\n5\r\nhel"));
    assert!(cut.starts_with("HTTP/1.1 400"), "{cut}");
    server.stop();
}

/// One connection carries request after request to the same handler, and a client part way through
/// its request does not hold up another.
#[test]
fn test_serve_keeps_connections_open() {
    let server = Server::start("keepalive");
    let mut slow = server.connect();
    slow.write_all(b"POST / HTTP/1.1\r\nContent-Length: 4\r\n\r\nsl").unwrap();
    let mut kept = server.connect();
    for body in ["one", "two", "three"] {
        kept.write_all(post("/", body).as_bytes()).unwrap();
        let reply = Server::reply(&mut kept);
        assert!(reply.ends_with(&format!("POST [{body}]")) && !reply.contains("Connection"), "{reply}");
    }
    kept.write_all(post("/fault", "").as_bytes()).unwrap();
    let mut rest = String::new();
    kept.read_to_string(&mut rest).unwrap();
    assert!(rest.starts_with("HTTP/1.1 500") && rest.contains("Connection: close"), "{rest}");
    slow.write_all(b"ow").unwrap();
    assert!(Server::reply(&mut slow).ends_with("POST [slow]"));
    server.stop();
}
