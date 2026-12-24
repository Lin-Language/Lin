//! What a file holds while, and after, a stream is written to it: a sink that buffers must not be
//! told apart from one that writes each item as it arrives.

use super::*;

/// A path under the workspace's `target`, removed when dropped.
struct TempPath(PathBuf);

impl TempPath {
    fn new(name: &str) -> TempPath {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        TempPath(workspace_root().join(format!("target/lin_sink_{id}_{name}")))
    }

    fn with(name: &str, content: &str) -> TempPath {
        let path = TempPath::new(name);
        fs::write(&path.0, content).unwrap();
        path
    }

    fn str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }

    fn read(&self) -> String {
        fs::read_to_string(&self.0).unwrap()
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn numbered(from: usize, to: usize) -> String {
    (from..to).map(|i| format!("line {i}\n")).collect()
}

const IMPORTS: &str = r#"import { print, exit, stdinStream } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { readStream, writeStream, writeLines, lines, linesMax, drain, promise } from "std/stream"
import { map, filter, take, drop } from "std/iter"
import { readFile } from "std/fs"
import { gzip, gunzip } from "std/compress"
"#;

#[test]
fn test_a_buffered_sink_writes_every_line_whatever_its_length() {
    let text = format!("a\n\n{}\n\n\n{}\nlast\n", "x".repeat(200_000), "y".repeat(65_535));
    let input = TempPath::with("in", &(text.clone() + &numbered(0, 20_000)));
    let (out, raw, zipped, back) = (TempPath::new("out"), TempPath::new("raw"), TempPath::new("gz"), TempPath::new("back"));
    run(&format!(
        r#"{IMPORTS}
print(toString(readStream("{i}").lines().writeLines("{o}").drain()))
print(toString(readStream("{i}").writeStream("{r}").drain()))
print(toString(readStream("{i}").gzip().writeStream("{z}").drain()))
print(toString(readStream("{z}").gunzip().lines().drop(2).take(20000).writeLines("{b}").drain()))
"#,
        i = input.str(), o = out.str(), r = raw.str(), z = zipped.str(), b = back.str()
    ));
    assert_eq!(out.read(), input.read());
    assert_eq!(raw.read(), input.read());
    let want: String = input.read().lines().skip(2).take(20_000).map(|l| format!("{l}\n")).collect();
    assert_eq!(back.read(), want);
}

#[test]
fn test_an_upstream_error_leaves_the_lines_before_it_in_the_file() {
    let input = TempPath::with("in", &format!("{}{}\nafter\n", numbered(0, 100), "z".repeat(200_000)));
    let out = TempPath::new("out");
    let printed = run(&format!(
        r#"{IMPORTS}
val r = readStream("{i}").linesMax(100000).writeLines("{o}").drain()
if r is Error then print("failed")
"#,
        i = input.str(), o = out.str()
    ));
    assert_eq!(printed, ["failed"]);
    assert_eq!(out.read(), numbered(0, 100));
}

#[test]
fn test_a_step_sees_the_lines_written_before_it_and_a_fault_or_exit_keeps_them() {
    let input = TempPath::with("in", &numbered(0, 10));
    let (seen, faulted, exited) = (TempPath::new("seen"), TempPath::new("fault"), TempPath::new("exit"));
    let printed = run(&format!(
        r#"{IMPORTS}
val count = (): Int32 =>
  val t = readFile("{s}")
  return if t is String then t.length() else 0
print(toString(readStream("{i}").lines().map(l => "${{count()}}").writeLines("{s}").drain()))
"#,
        i = input.str(), s = seen.str()
    ));
    assert_eq!(printed, ["null"]);
    assert_eq!(seen.read().lines().take(3).collect::<Vec<_>>(), ["0", "2", "4"]);

    run_expect_err(&format!(
        r#"{IMPORTS}
val few = [0]
readStream("{i}").lines().map(l => if l == "line 5" then "${{few[1]}}" else l).writeLines("{f}").drain()
"#,
        i = input.str(), f = faulted.str()
    ));
    assert_eq!(faulted.read(), numbered(0, 5));

    run(&format!(
        r#"{IMPORTS}
readStream("{i}").lines().map(l =>
  if l == "line 5" then exit(0)
  return l).writeLines("{e}").drain()
"#,
        i = input.str(), e = exited.str()
    ));
    assert_eq!(exited.read(), numbered(0, 5));
}

#[test]
fn test_a_program_ending_while_a_sink_is_driven_leaves_whole_lines() {
    let input = TempPath::with("in", &numbered(0, 400_000));
    let out = TempPath::new("out");
    run(&format!(
        r#"{IMPORTS}
val p = readStream("{i}").lines().writeLines("{o}").promise()
val wait = (): Null =>
  val t = readFile("{o}")
  if t is String then
    if t.length() != 0 then return null
  return wait()
wait()
"#,
        i = input.str(), o = out.str()
    ));
    let got = out.read();
    assert!(!got.is_empty() && got.ends_with('\n'), "not whole lines: {} bytes", got.len());
    assert!(numbered(0, 400_000).starts_with(&got));
}

#[test]
fn test_lines_from_a_slow_stdin_are_in_the_file_while_the_program_waits() {
    let out = TempPath::new("out");
    let bin = compiled_ok(
        lin_cmd(),
        &format!("{IMPORTS}\nprint(toString(stdinStream().lines().writeLines(\"{}\").drain()))\n", out.str()),
    );
    let mut child = Command::new(&bin).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    std::io::Write::write_all(&mut stdin, b"first\n").unwrap();
    let started = std::time::Instant::now();
    while fs::read_to_string(&out.0).unwrap_or_default() != "first\n" {
        assert!(started.elapsed().as_secs() < 30, "the line did not reach the file");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn test_a_sink_reports_a_full_disk() {
    if !std::path::Path::new("/dev/full").exists() {
        return;
    }
    let input = TempPath::with("in", &numbered(0, 10));
    let printed = run(&format!(
        r#"{IMPORTS}
if readStream("{i}").lines().writeLines("/dev/full").drain() is Error then print("failed")
"#,
        i = input.str()
    ));
    assert_eq!(printed, ["failed"]);
}
