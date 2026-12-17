//! The `plopp` binary as a user runs it. `new`, `validate` and `dev` need no Plopp; the socket commands talk to
//! a stand-in (`stand_in`), so these tests build and run from this repo alone.
mod stand_in;

use serde_json::{json, Value};
use stand_in::{short_dir, StandIn};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_plopp");

/// Every run of the CLI goes through here: `PLOPP_START` is empty, so no test starts the real Plopp app.
fn plopp_cmd() -> Command {
    let mut c = Command::new(BIN);
    c.env("PLOPP_START", "");
    c
}

/// Runs `plopp <args>` in `cwd` with the support folder `support`.
fn run(support: &Path, cwd: &Path, args: &[&str]) -> Output {
    plopp_cmd().args(args).current_dir(cwd).env("PLOPP_SUPPORT", support).output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn json_out(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", stdout(o)))
}

fn app(id: &str, name: &str, version: Option<&str>) -> Value {
    json!({ "id": id, "name": name, "description": "", "version": version, "group": null, "tags": [], "starred": false,
            "last_opened": null, "added_at": 1_760_000_000, "folder": format!("{name}.plppx"), "path": format!("/tmp/no-such-library/{name}.plppx") })
}

/// Plopp with Notes and Todo 1.0 in the library, sharing off and no other host.
fn answers(method: &str, params: &Value) -> Result<Value, Value> {
    match (method, params["app"].as_str()) {
        ("ls", _) => Ok(json!({ "apps": [app("com.x.notes", "Notes", None), app("com.x.todo", "Todo", Some("1.0"))], "problems": [] })),
        ("hosts", _) => Ok(json!({ "hosts": [{ "name": "This Mac", "this_mac": true, "connected": true, "sharing": { "state": "off" } }] })),
        ("open", Some("notes")) => Ok(json!({ "id": "com.x.notes", "name": "Notes" })),
        ("open", Some("Todo")) => Err(json!({ "code": "ambiguous", "message": "2 apps are called \"Todo\"; use the id: com.x.todo, com.y.todo", "details": { "ids": ["com.x.todo", "com.y.todo"] } })),
        ("open", Some(other)) => Err(json!({ "code": "not_found", "message": format!("no app \"{other}\" in the library") })),
        _ => panic!("no answer for {method} {params}"),
    }
}

#[test]
fn without_plopp_the_socket_commands_say_so_and_exit_3() {
    let t = tempfile::tempdir().unwrap();
    for cmd in [&["ls"][..], &["open", "Todo"], &["hosts"]] {
        let o = run(t.path(), t.path(), cmd);
        assert_eq!(o.status.code(), Some(3), "{cmd:?}");
        assert!(stderr(&o).starts_with("plopp: Plopp is not running"), "{cmd:?}: {}", stderr(&o));
        assert!(o.stdout.is_empty());
    }
    let o = run(t.path(), t.path(), &["ls", "--json"]);
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(json_out(&o)["error"]["code"], "not_running");
}

#[test]
fn ls_prints_the_library_as_text_and_as_json() {
    let p = StandIn::start(answers);
    let o = run(&p.support(), p.dir(), &["ls"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let text = stdout(&o);
    assert!(text.starts_with("NAME") && text.contains("com.x.todo") && text.contains("never"), "{text}");
    let o = run(&p.support(), p.dir(), &["ls", "--json"]);
    assert_eq!(json_out(&o), answers("ls", &json!({})).unwrap(), "the result as Plopp sent it");
    assert_eq!(p.requests(), [("ls".into(), json!({})), ("ls".into(), json!({}))]);
}

#[test]
fn open_sends_the_name_and_prints_the_app_or_the_matches() {
    let p = StandIn::start(answers);
    let o = run(&p.support(), p.dir(), &["open", "notes"]);
    assert_eq!(stdout(&o), "Opened Notes (com.x.notes) in Plopp.\n");
    assert_eq!(p.requests(), [("open".into(), json!({ "app": "notes" }))]);
    let o = run(&p.support(), p.dir(), &["open", "--json", "Todo"]);
    let e = json_out(&o);
    assert_eq!((e["error"]["code"].clone(), e["error"]["details"]["ids"].clone()), (json!("ambiguous"), json!(["com.x.todo", "com.y.todo"])));
    let o = run(&p.support(), p.dir(), &["open", "Clock"]);
    assert_eq!((o.status.code(), stderr(&o)), (Some(1), "plopp: no app \"Clock\" in the library\n".into()));
}

#[test]
fn hosts_prints_this_mac_and_the_other_hosts() {
    let p = StandIn::start(answers);
    let o = run(&p.support(), p.dir(), &["hosts"]);
    assert_eq!((o.status.code(), stdout(&o)), (Some(0), "NAME      ADDRESS  STATUS\nThis Mac  -        sharing off\n".into()));
    let p = StandIn::start(|_, _| {
        let away = |id: &str, name: &str, reason: &str| json!({ "id": id, "name": name, "this_mac": false, "address": "100.64.0.9:4747", "connected": false, "connection": { "state": "not_connected", "reason": reason } });
        Ok(json!({ "hosts": [
            { "name": "This Mac", "this_mac": true, "connected": true, "sharing": { "state": "on", "address": "100.101.42.7:4747" } },
            away("a1", "Mac mini", "not_reachable"), away("b2", "Studio\u{1b}[2J", "wrong_token"),
        ] }))
    });
    let o = run(&p.support(), p.dir(), &["hosts"]);
    assert_eq!(o.status.code(), Some(0), "a host that is not connected is not a failure: {}", stderr(&o));
    let row = |name: &str, address: &str, status: &str| format!("{name:<10}  {address:<17}  {status}\n");
    let want = [row("NAME", "ADDRESS", "STATUS"), row("This Mac", "100.101.42.7:4747", "sharing on"), row("Mac mini", "100.64.0.9:4747", "not connected: not reachable"), row("Studio [2J", "100.64.0.9:4747", "not connected: wrong token")];
    assert_eq!(stdout(&o), want.concat());
}

#[test]
fn a_closed_stdout_is_not_a_crash() {
    let p = StandIn::start(answers);
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader); // as `plopp ls | head -0`: nobody reads
    let status = plopp_cmd().arg("ls").env("PLOPP_SUPPORT", p.support()).stdout(writer).status().unwrap();
    assert_eq!(status.code(), Some(0), "no panic on a broken pipe");
}

#[test]
fn a_busy_plopp_is_reported() {
    let p = StandIn::busy();
    let o = run(&p.support(), p.dir(), &["hosts"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).starts_with("plopp: Plopp serves at most 8 connections"), "{}", stderr(&o));
}

/// Plopp's `add`: Todo 1.0 is in the library; the new copy is 1.1.
fn add_answers(method: &str, params: &Value) -> Result<Value, Value> {
    if method == "ls" {
        return answers(method, params);
    }
    let path = params["path"].as_str().unwrap();
    match (path.rsplit('/').next().unwrap(), params["if_exists"].as_str()) {
        ("Clock.plppx", None) => Ok(json!({ "status": "added", "id": "com.x.clock" })),
        ("Same.plppx", None | Some("keep_both")) => Ok(json!({ "status": "unchanged", "id": "com.x.todo" })),
        ("Todo.plppx", None) => Err(json!({ "code": "exists", "message": "com.x.todo is in the library (1.0); the new copy is 1.1. Send if_exists \"replace\" or \"keep_both\".", "details": { "id": "com.x.todo", "existing_version": "1.0", "incoming_version": "1.1" } })),
        ("Todo.plppx", Some("keep_both")) => Ok(json!({ "status": "kept_both", "id": "com.x.todo.copy2" })),
        (_, Some("replace")) => Ok(json!({ "status": "replaced", "id": "com.x.todo" })),
        _ => Err(json!({ "code": "not_found", "message": format!("there is no file or folder at {path}") })),
    }
}

#[test]
fn add_sends_an_absolute_path_and_the_flag_and_prints_the_answer() {
    let p = StandIn::start(add_answers);
    let cwd = p.dir().canonicalize().unwrap();
    let add = |args: &[&str]| run(&p.support(), &cwd, &[&["add"], args].concat());
    let sent = |name: &str| cwd.join(name).display().to_string();
    let o = add(&["Clock.plppx"]);
    assert_eq!((o.status.code(), stdout(&o)), (Some(0), "Added com.x.clock to Plopp.\n".into()), "{}", stderr(&o));
    assert_eq!(p.requests(), [("add".into(), json!({ "path": sent("Clock.plppx") }))]);
    let o = add(&["Todo.plppx", "--keep-both"]);
    assert_eq!(stdout(&o), "Added the new copy as com.x.todo.copy2; the other one stays.\n");
    let o = add(&["Todo.plppx", "--replace"]);
    assert_eq!(stdout(&o), "Replaced com.x.todo; its data is kept.\n");
    let flags: Vec<Value> = p.requests().into_iter().map(|(_, params)| params["if_exists"].clone()).collect();
    assert_eq!(flags, [json!("keep_both"), json!("replace")]);
    let o = add(&["Same.plppx"]);
    assert_eq!(stdout(&o), "com.x.todo is already in Plopp in this version; nothing was copied. Run again with --replace to copy it anyway (its data is kept).\n");
    let o = add(&["--json", "Same.plppx"]);
    assert_eq!(json_out(&o), json!({ "status": "unchanged", "id": "com.x.todo" }));
    p.requests();
    let o = add(&["Todo.plppx", "--replace", "--keep-both"]);
    assert_eq!(o.status.code(), Some(2), "wrong usage: {}", stderr(&o));
    assert_eq!(p.requests(), [], "nothing was sent");
}

#[test]
fn add_of_another_version_names_the_flags() {
    let p = StandIn::start(add_answers);
    fs::create_dir(p.dir().join("Todo.plppx")).unwrap();
    let o = run(&p.support(), p.dir(), &["add", "Todo.plppx"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(stderr(&o), "plopp: com.x.todo is already in Plopp (1.0); the new copy is 1.1. Run again with --replace (keeps the app's data) or --keep-both (adds it under a new id).\n");
    let o = run(&p.support(), p.dir(), &["add", "--json", "Todo.plppx"]);
    let e = json_out(&o);
    assert_eq!((e["error"]["code"].clone(), e["error"]["details"].clone()), (json!("exists"), json!({ "id": "com.x.todo", "existing_version": "1.0", "incoming_version": "1.1" })));
}

/// A library folder for one run of the tests.
fn library() -> PathBuf {
    std::env::temp_dir().join(format!("plopp-cli-test-{}", std::process::id()))
}

#[test]
fn a_second_folder_with_the_same_id_in_the_library_folder_gets_no_flag_hint() {
    // The path of the held app and the path of the new one have the same parent: the library folder.
    let p = StandIn::start(|method, _| {
        let held = library().join("Todo.plppx");
        match method {
            "ls" => Ok(json!({ "apps": [{ "id": "com.x.todo", "path": held }], "problems": [] })),
            _ => Err(json!({ "code": "exists", "message": "com.x.todo is already in the library in the folder Todo.plppx (1.0); the folder Todo v2.plppx has it as 1.1. Remove one of the two folders.", "details": { "id": "com.x.todo" } })),
        }
    });
    let dup = library().join("Todo v2.plppx");
    fs::create_dir_all(&dup).unwrap();
    fs::create_dir_all(library().join("Todo.plppx")).unwrap();
    let o = run(&p.support(), p.dir(), &["add", dup.to_str().unwrap()]);
    fs::remove_dir_all(library()).unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("Remove one of the two folders") && !stderr(&o).contains("--replace"), "{}", stderr(&o));
}

#[test]
fn a_message_from_plopp_is_printed_as_plain_text() {
    let p = StandIn::start(add_answers);
    let o = run(&p.support(), Path::new("/"), &["add", "/nowhere/Ev\u{1b}[2Jil\u{202e}\n.plppx"]);
    assert_eq!(stderr(&o), "plopp: there is no file or folder at /nowhere/Ev [2Jil .plppx\n");
}

#[test]
fn a_path_that_is_not_utf8_is_refused_without_a_crash() {
    use std::os::unix::ffi::OsStrExt;
    let p = StandIn::start(add_answers);
    let path = std::ffi::OsStr::from_bytes(b"/tmp/\xff.plppx");
    let o = plopp_cmd().arg("add").arg(path).env("PLOPP_SUPPORT", p.support()).output().unwrap();
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert_eq!(stderr(&o), "plopp: the path /tmp/\u{fffd}.plppx is not UTF-8 text; Plopp takes only UTF-8 paths\n");
    assert_eq!(p.requests(), [], "nothing was sent");
}

#[test]
fn new_makes_a_blank_bundle_and_refuses_a_taken_name() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().canonicalize().unwrap(); // the CLI sees /private/var/…, not /var/…
    let run = |args: &[&str]| plopp_cmd().args(args).current_dir(&dir).output().unwrap();
    let o = run(&["new", "Unit Tool"]);
    assert_eq!(stdout(&o), format!("Made Unit Tool (local.unit-tool) at {}.\nNext: build it, then plopp validate, plopp dev, plopp add.\n", dir.join("Unit Tool.plppx").display()));
    let page = fs::read_to_string(dir.join("Unit Tool.plppx/index.html")).unwrap();
    assert!(page.contains("<h1>Unit Tool</h1>") && !page.contains("tasks"), "the default template is blank");
    let o = run(&["new", "--json", "Unit Tool"]);
    assert_eq!((o.status.code(), json_out(&o)["error"]["code"].clone()), (Some(1), json!("exists")));
    let o = run(&["new", "X", "--template", "kanban"]);
    assert_eq!(o.status.code(), Some(2), "an unknown template is wrong usage");
}

#[test]
fn new_then_validate_passes_and_a_broken_link_fails() {
    let t = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| plopp_cmd().args(args).current_dir(t.path()).output().unwrap();
    for template in ["todo", "notes", "blank"] {
        let name = format!("My {template}");
        let o = run(&["new", &name, "--template", template]);
        assert!(o.status.success(), "{}", stderr(&o));
        let v = run(&["validate", &format!("{name}.plppx")]);
        assert_eq!(v.status.code(), Some(0), "{template}: {}", stdout(&v));
        assert!(stdout(&v).contains("is a valid bundle."), "{}", stdout(&v));
    }
    fs::write(t.path().join("My todo.plppx/index.html"), "<title>x</title><script src=\"app.js\"></script>").unwrap();
    let v = run(&["validate", "--json", "My todo.plppx"]);
    assert_eq!(v.status.code(), Some(1));
    let r = json_out(&v);
    assert_eq!(r["ok"], false);
    assert_eq!(r["errors"][0], json!({"code": "missing_file", "file": "index.html", "message": "app.js is not in the bundle"}));
    assert_eq!(r["warnings"][0]["code"], "no_guard");
}

#[test]
fn dev_serves_until_ctrl_c_and_removes_its_temp_folder() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::Stdio;
    let t = tempfile::tempdir().unwrap();
    assert!(plopp_cmd().args(["new", "Todo", "--template", "todo"]).current_dir(t.path()).status().unwrap().success());
    let mut child = plopp_cmd().args(["dev", "--json", "Todo.plppx"]).current_dir(t.path()).stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    lines.read_line(&mut first).unwrap();
    let info: Value = serde_json::from_str(&first).unwrap();
    assert_eq!((info["id"].clone(), info["name"].clone()), (json!("local.todo"), json!("Todo")));
    let url = info["url"].as_str().unwrap();
    let port: u16 = url.trim_start_matches("http://127.0.0.1:").trim_end_matches('/').parse().unwrap();
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(s, "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").unwrap();
    let mut page = String::new();
    s.read_to_string(&mut page).unwrap();
    assert!(page.starts_with("HTTP/1.1 200") && page.contains("window.__PLOPP__") && page.contains("<title>Todo</title>"), "{page}");
    let data = PathBuf::from(info["data_folder"].as_str().unwrap());
    assert!(data.join("kv.sqlite").is_file());
    assert!(Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap().success());
    assert!(child.wait().unwrap().success());
    assert!(!data.exists(), "the temp folder is removed");
}

#[test]
fn version_prints_the_cargo_version_without_a_command() {
    for flag in ["--version", "-V"] {
        let out = plopp_cmd().arg(flag).output().unwrap();
        assert_eq!((out.status.code(), stdout(&out)), (Some(0), format!("plopp {}\n", env!("CARGO_PKG_VERSION"))), "{}", stderr(&out));
    }
}

#[test]
fn the_cli_s_own_messages_are_plain_too() {
    let t = tempfile::tempdir().unwrap();
    let o = plopp_cmd().args(["ls"]).current_dir(t.path()).env("PLOPP_SUPPORT", t.path().join("a\u{1b}[2Jb")).output().unwrap();
    assert_eq!(o.status.code(), Some(3));
    assert!(stderr(&o).contains("/a [2Jb/control.sock"), "{}", stderr(&o));
}

#[test]
fn add_without_plopp_says_so() {
    let t = tempfile::tempdir().unwrap();
    let o = plopp_cmd().args(["add", "x.plppx"]).current_dir(t.path()).env("PLOPP_SUPPORT", t.path()).output().unwrap();
    assert_eq!(o.status.code(), Some(3));
    assert!(stderr(&o).starts_with("plopp: Plopp is not running"), "{}", stderr(&o));
}

/// Runs `plopp <args>` while no Plopp runs, with a starter that only touches a marker file; the test then
/// starts the stand-in at the CLI's support folder, as the app would, and returns the CLI's output.
fn start_then_serve(args: &[&str]) -> Output {
    let t = short_dir();
    let marker = t.path().join("started");
    let mut cmd = plopp_cmd();
    cmd.args(args).env("PLOPP_SUPPORT", t.path().join("s")).env("PLOPP_START", format!("touch {}", marker.display()));
    let cli = std::thread::spawn(move || cmd.output().unwrap());
    for _ in 0..100 {
        if marker.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(marker.exists(), "the CLI ran the starter");
    let _p = StandIn::start_in(t, answers);
    cli.join().unwrap()
}

#[test]
fn a_socket_command_starts_plopp_and_waits_for_it() {
    let o = start_then_serve(&["ls", "--json"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(json_out(&o)["apps"].as_array().unwrap().len(), 2);
    assert_eq!(stdout(&o).lines().count(), 1, "stdout is exactly the JSON line: {}", stdout(&o));
    assert_eq!(stderr(&o), "", "--json writes nothing extra");
    let o = start_then_serve(&["ls"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stderr(&o).contains("plopp: starting Plopp \u{2026}"), "{}", stderr(&o));
    assert!(stdout(&o).starts_with("NAME") && stdout(&o).contains("com.x.todo"), "{}", stdout(&o));
}

#[test]
fn a_plopp_that_cannot_be_started_is_reported() {
    let t = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| plopp_cmd().args(args).env("PLOPP_SUPPORT", t.path()).env("PLOPP_START", "false").output().unwrap();
    let o = run(&["hosts"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(stderr(&o).contains("plopp: starting Plopp") && stderr(&o).contains("plopp: Plopp is not running and could not be started"), "{}", stderr(&o));
    assert!(o.stdout.is_empty());
    let o = run(&["hosts", "--json"]);
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(json_out(&o)["error"]["code"], "not_running");
}
