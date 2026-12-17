//! The client side of Plopp's control socket: one JSON request per line, ending with `\n`,
//! one JSON response per line, snake_case keys.
use crate::fail::Fail;
use crate::text::plain;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Plopp's bundle id; its support folder is `~/Library/Application Support/<IDENTIFIER>`.
pub const IDENTIFIER: &str = "app.plopp.Plopp";
/// How long the CLI waits for an answer. `add` copies and unpacks up to 50 MB, so it waits longer.
pub const ANSWER_WAIT: Duration = Duration::from_secs(15);
pub const ADD_WAIT: Duration = Duration::from_secs(120);
/// Longest answer line the CLI reads (a big library in `ls`).
pub const MAX_ANSWER_BYTES: u64 = 16 * 1024 * 1024;

/// `PLOPP_SUPPORT` (the same variable the app reads; tests and development), else the support folder in `home`.
pub fn socket_path(env: Option<String>, home: Option<PathBuf>) -> Option<PathBuf> {
    let support = match env.filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => home?.join("Library/Application Support").join(IDENTIFIER),
    };
    Some(support.join("control.sock"))
}

pub(crate) fn not_running(path: &Path) -> Fail {
    Fail::new("not_running", format!("Plopp is not running (no answer at {}). Start Plopp and try again.", path.display()))
}

/// Sends one request and returns its `result`; an `error` answer becomes a `Fail` with the same code.
pub fn call(path: &Path, method: &str, params: Value, wait: Duration) -> Result<Value, Fail> {
    let stream = match UnixStream::connect(path) {
        Ok(s) => s,
        // No socket file, or a file left by a Plopp that crashed.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => return Err(not_running(path)),
        Err(e) => return Err(Fail::new("io", format!("cannot reach Plopp at {}: {e}", path.display()))),
    };
    exchange(&stream, method, params, wait)
}

/// One request and its answer on an open connection.
fn exchange(stream: &UnixStream, method: &str, params: Value, wait: Duration) -> Result<Value, Fail> {
    // macOS refuses both (EINVAL) once Plopp has closed the connection (a `busy` answer); a closed
    // connection cannot block, so that error does not count.
    let _ = stream.set_read_timeout(Some(wait));
    let _ = stream.set_write_timeout(Some(ANSWER_WAIT));
    let mut line = serde_json::to_vec(&json!({ "id": 1, "method": method, "params": params })).expect("JSON");
    line.push(b'\n'); // without it Plopp answers only after the write side is shut down
    // A Plopp that is busy answers `busy` and closes at once: the send can fail, the answer is still there.
    let sent = (&*stream).write_all(&line);
    let mut answer = Vec::new();
    let read = BufReader::new(std::io::Read::take(stream, MAX_ANSWER_BYTES)).read_until(b'\n', &mut answer);
    match (read, sent) {
        (Ok(n), _) if n > 0 => parse(&answer),
        (_, Err(e)) => Err(e.into()),
        (Err(e), _) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            Err(Fail::new("no_answer", format!("Plopp did not answer within {} seconds", wait.as_secs())))
        }
        (Err(e), _) => Err(e.into()),
        (Ok(_), _) => Err(Fail::new("no_answer", "Plopp closed the connection without an answer")),
    }
}

/// One answer line: `{"id":…,"result":…}` or `{"id":…,"error":{"code","message","details"?}}`.
pub fn parse(answer: &[u8]) -> Result<Value, Fail> {
    let bad = || Fail::new("bad_answer", "Plopp sent an answer the CLI does not understand; are Plopp and the CLI the same version?");
    let mut v: Value = serde_json::from_slice(answer).map_err(|_| bad())?;
    if let Some(result) = v.get_mut("result") {
        return Ok(result.take());
    }
    let error = v.get("error").ok_or_else(bad)?;
    let code = error["code"].as_str().ok_or_else(bad)?;
    let message = error["message"].as_str().unwrap_or("");
    Err(Fail { code: plain(code), message: plain(message), details: error.get("details").cloned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_is_in_the_support_folder_or_in_plopp_support() {
        let home = Some(PathBuf::from("/Users/a"));
        assert_eq!(socket_path(None, home.clone()), Some(PathBuf::from("/Users/a/Library/Application Support/app.plopp.Plopp/control.sock")));
        assert_eq!(socket_path(Some(String::new()), home.clone()).unwrap(), PathBuf::from("/Users/a/Library/Application Support/app.plopp.Plopp/control.sock"));
        assert_eq!(socket_path(Some("/tmp/s".into()), home).unwrap(), PathBuf::from("/tmp/s/control.sock"));
        assert_eq!(socket_path(None, None), None);
    }

    #[test]
    fn parse_gives_the_result_or_the_error_with_plain_text() {
        assert_eq!(parse(br#"{"id":1,"result":{"hosts":[]}}"#).unwrap(), json!({"hosts": []}));
        let e = parse(b"{\"id\":1,\"error\":{\"code\":\"not_found\",\"message\":\"no app \\\"a\\u001b[2Jb\\\" in the library\"}}\n").unwrap_err();
        assert_eq!((e.code.as_str(), e.message.as_str()), ("not_found", "no app \"a [2Jb\" in the library"));
        let e = parse(br#"{"error":{"code":"exists","message":"m","details":{"id":"com.x.a"}}}"#).unwrap_err();
        assert_eq!(e.details, Some(json!({"id": "com.x.a"})));
        for bad in [&b"not json"[..], br#"{"id":1}"#, br#"{"error":{"message":"no code"}}"#] {
            assert_eq!(parse(bad).unwrap_err().code, "bad_answer");
        }
    }

    #[test]
    fn no_socket_means_plopp_is_not_running() {
        let t = tempfile::tempdir().unwrap();
        let e = call(&t.path().join("control.sock"), "ls", json!({}), ANSWER_WAIT).unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code()), ("not_running", 3));
        // A socket file nobody serves (Plopp crashed).
        let stale = t.path().join("stale.sock");
        drop(std::os::unix::net::UnixListener::bind(&stale).unwrap());
        // A test thread that spawns a process (fork) holds a copy of the closed listener until its exec,
        // and the socket still accepts for that moment: wait until it refuses.
        while UnixStream::connect(&stale).is_ok() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(call(&stale, "ls", json!({}), ANSWER_WAIT).unwrap_err().code, "not_running");
    }

    #[test]
    fn an_answer_that_came_before_the_send_failed_is_still_read() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        (&theirs).write_all(b"{\"id\":null,\"error\":{\"code\":\"busy\",\"message\":\"Plopp serves at most 8 connections at a time; try again\"}}\n").unwrap();
        drop(theirs); // closed before the request: the send fails with a broken pipe
        let e = exchange(&ours, "hosts", json!({}), ANSWER_WAIT).unwrap_err();
        assert_eq!(e.code, "busy");
    }

    #[test]
    fn a_plopp_that_does_not_answer_times_out() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("c.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap(); // takes the connection, never answers
        let e = call(&path, "ls", json!({}), Duration::from_millis(200)).unwrap_err();
        assert_eq!(e.code, "no_answer");
    }
}
