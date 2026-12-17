//! Starts Plopp when it does not run, and waits for its control socket.
use crate::client::{not_running, IDENTIFIER};
use crate::fail::Fail;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long the CLI waits for the socket, counted from the start of the starter.
pub const START_WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(100);

/// The command that starts Plopp, from `PLOPP_START`, `PLOPP_SUPPORT` and `PLOPP_LIBRARY`: not set, Launch Services
/// (`open -g -b`, which does not pass the CLI's environment on, so the two folders go as `--env`); empty, none;
/// else the value as a shell command.
pub fn starter(start_env: Option<String>, support: Option<String>, library: Option<String>) -> Option<Command> {
    match start_env {
        Some(v) if v.is_empty() => None,
        Some(v) => {
            let mut c = Command::new("/bin/sh");
            c.arg("-c").arg(v);
            Some(c)
        }
        None => {
            let mut c = Command::new("/usr/bin/open");
            c.args(["-g", "-b", IDENTIFIER]);
            for (name, value) in [("PLOPP_SUPPORT", support), ("PLOPP_LIBRARY", library)] {
                if let Some(v) = value.filter(|v| !v.is_empty()) {
                    c.arg("--env").arg(format!("{name}={v}"));
                }
            }
            Some(c)
        }
    }
}

/// Spawns the starter (it may keep running), then waits up to `wait` (from its start) until `sock` accepts a connection.
pub fn start_and_wait(starter: Option<Command>, sock: &Path, wait: Duration) -> Result<(), Fail> {
    let Some(mut starter) = starter else { return Err(not_running(sock)) };
    let began = Instant::now();
    let shown = std::iter::once(starter.get_program()).chain(starter.get_args()).map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" ");
    let could_not = |why: String| Fail::new("not_running", format!("Plopp is not running and could not be started ({shown} failed: {why}). Start Plopp and try again."));
    let mut child = starter.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| could_not(e.to_string()))?;
    loop {
        // The probe connection is closed at once; a socket that accepts is Plopp's, which binds atomically.
        // A starter that still runs is left alone: it may be Plopp itself.
        if UnixStream::connect(sock).is_ok() {
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(s)) if !s.success() => return Err(could_not(s.to_string())),
            Err(e) => return Err(could_not(e.to_string())),
            _ => {}
        }
        let left = wait.saturating_sub(began.elapsed());
        if left.is_zero() {
            return Err(Fail::new("not_running", format!("Plopp did not answer within {} seconds after it was started (no answer at {}). Look at Plopp's window, or quit a Plopp that runs with another support folder, then try again.", wait.as_secs(), sock.display())));
        }
        std::thread::sleep(POLL.min(left));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::net::UnixListener;

    fn parts(c: &Command) -> (String, Vec<String>) {
        (c.get_program().to_string_lossy().into(), c.get_args().map(|a| a.to_string_lossy().into_owned()).collect())
    }
    fn sh(cmd: &str) -> Option<Command> {
        starter(Some(cmd.into()), None, None)
    }

    #[test]
    fn the_starter_is_open_by_bundle_id_a_shell_command_or_none() {
        let (program, args) = parts(&starter(None, None, None).unwrap());
        assert_eq!((program.as_str(), args), ("/usr/bin/open", vec!["-g".into(), "-b".into(), "app.plopp.Plopp".into()]));
        let (_, args) = parts(&starter(None, Some("/s".into()), Some("/l".into())).unwrap());
        assert_eq!(args[3..], ["--env", "PLOPP_SUPPORT=/s", "--env", "PLOPP_LIBRARY=/l"]);
        let (_, args) = parts(&starter(None, Some(String::new()), None).unwrap());
        assert_eq!(args.len(), 3, "an empty value is not passed");
        assert!(starter(Some(String::new()), None, None).is_none());
        let c = sh("x y").unwrap();
        assert_eq!(c.get_program(), OsStr::new("/bin/sh"));
        assert_eq!(parts(&c).1, ["-c", "x y"]);
    }

    #[test]
    fn no_starter_is_the_plain_not_running_failure() {
        let e = start_and_wait(None, Path::new("/nowhere/control.sock"), START_WAIT).unwrap_err();
        assert_eq!(e.code, "not_running");
        assert!(e.message.starts_with("Plopp is not running (no answer at /nowhere/control.sock)") && e.message.ends_with("Start Plopp and try again."), "{}", e.message);
    }

    #[test]
    fn a_starter_that_fails_is_reported() {
        let e = start_and_wait(sh("false"), Path::new("/nowhere/control.sock"), START_WAIT).unwrap_err();
        assert_eq!(e.code, "not_running");
        assert!(e.message.contains("could not be started") && e.message.contains("false"), "{}", e.message);
    }

    #[test]
    fn a_socket_that_does_not_come_ends_the_wait() {
        let t = tempfile::tempdir().unwrap();
        let began = Instant::now();
        let e = start_and_wait(sh("true"), &t.path().join("control.sock"), Duration::from_millis(300)).unwrap_err();
        assert_eq!(e.code, "not_running");
        assert!(e.message.contains("did not answer within"), "{}", e.message);
        assert!(began.elapsed() >= Duration::from_millis(300) && began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
    }

    #[test]
    fn a_starter_that_keeps_running_does_not_hold_the_cli_past_the_wait() {
        let t = tempfile::tempdir().unwrap();
        let began = Instant::now();
        let e = start_and_wait(sh("sleep 5"), &t.path().join("control.sock"), Duration::from_millis(300)).unwrap_err();
        assert!(e.message.contains("did not answer within"), "{}", e.message);
        assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
    }

    #[test]
    fn a_socket_that_comes_during_the_wait_is_ready() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("control.sock");
        let at = path.clone();
        let binder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            UnixListener::bind(at).unwrap()
        });
        assert_eq!(start_and_wait(sh("true"), &path, Duration::from_secs(5)), Ok(()));
        drop(binder.join().unwrap());
    }
}
