//! A stand-in for the Plopp app: the control socket with answers that the test gives. It writes down the
//! requests it gets. The answers in `cli.rs` are copies of the app's; the app's own tests run this CLI
//! against its real socket.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The answer for a method and its params: `Ok` is the `result`, `Err` the `error`.
pub type Answer = fn(&str, &Value) -> Result<Value, Value>;

pub struct StandIn {
    t: tempfile::TempDir,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
}

/// A temp folder under /tmp: a socket path has at most 103 bytes on macOS.
pub fn short_dir() -> tempfile::TempDir {
    tempfile::Builder::new().prefix("pc").tempdir_in("/tmp").unwrap()
}

impl StandIn {
    pub fn start(answer: Answer) -> Self {
        Self::start_in(short_dir(), answer)
    }

    /// Serves `<t>/s/control.sock` until the test process ends.
    pub fn start_in(t: tempfile::TempDir, answer: Answer) -> Self {
        let listener = Self::listen(t.path());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                serve(stream.unwrap(), answer, &seen);
            }
        });
        Self { t, requests }
    }

    /// A Plopp that has no free connection: it answers `busy` without reading, and closes.
    pub fn busy() -> Self {
        let t = short_dir();
        let listener = Self::listen(t.path());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let _ = stream.unwrap().write_all(b"{\"id\":null,\"error\":{\"code\":\"busy\",\"message\":\"Plopp serves at most 8 connections at a time; try again\"}}\n");
            }
        });
        Self { t, requests: Arc::default() }
    }

    fn listen(t: &Path) -> UnixListener {
        std::fs::create_dir_all(t.join("s")).unwrap();
        UnixListener::bind(t.join("s/control.sock")).unwrap()
    }

    pub fn dir(&self) -> &Path {
        self.t.path()
    }

    /// The folder for `PLOPP_SUPPORT`.
    pub fn support(&self) -> PathBuf {
        self.t.path().join("s")
    }

    /// The requests since the last call: method and params.
    pub fn requests(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut self.requests.lock().unwrap())
    }
}

fn serve(stream: UnixStream, answer: Answer, seen: &Mutex<Vec<(String, Value)>>) {
    let mut line = String::new();
    // A connection without a line is the CLI's look if Plopp is there.
    if BufReader::new(&stream).read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    assert!(line.ends_with('\n'), "a request is one line: {line:?}");
    let req: Value = serde_json::from_str(&line).unwrap();
    let method = req["method"].as_str().unwrap();
    let body = match answer(method, &req["params"]) {
        Ok(result) => json!({ "id": req["id"], "result": result }),
        Err(error) => json!({ "id": req["id"], "error": error }),
    };
    seen.lock().unwrap().push((method.to_string(), req["params"].clone()));
    let _ = (&stream).write_all(format!("{body}\n").as_bytes());
}
