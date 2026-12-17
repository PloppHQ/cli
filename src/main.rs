//! `plopp`: make, check and test app bundles, and add them to Plopp.
mod client;
mod dev;
mod fail;
mod new;
mod render;
mod start;
mod text;
mod validate;

use clap::{Parser, Subcommand};
use client::{call, socket_path, ADD_WAIT, ANSWER_WAIT};
use start::{start_and_wait, START_WAIT};
use fail::{Fail, EXIT_FAILED};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "plopp", version, about = "Make, check and test apps for Plopp, and add them to Plopp")]
struct Cli {
    /// Print JSON (snake_case keys) instead of text; errors too, on stdout
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Make a new bundle <name>.plppx in the current folder
    New {
        name: String,
        #[arg(long, value_enum, default_value_t = new::Template::Blank)]
        template: new::Template,
    },
    /// Check a bundle: structure, plopp.json, size, links, SDK use
    Validate { bundle: PathBuf },
    /// Serve a bundle with a working SDK for browser tests (storage in a temp folder; Plopp is not needed)
    Dev { bundle: PathBuf },
    /// Add a bundle, a zip, an HTML file or a folder to Plopp
    Add {
        path: PathBuf,
        /// When Plopp has the app: replace it, also in the same version (its data is kept)
        #[arg(long, conflicts_with = "keep_both")]
        replace: bool,
        /// When Plopp has the app in another version: add this copy under a new id
        #[arg(long)]
        keep_both: bool,
    },
    /// List the apps in Plopp
    Ls,
    /// Open an app in Plopp, by id or by name
    Open { app: String },
    /// List the hosts Plopp knows
    Hosts,
}

/// Writes to stdout. A reader that went away (`plopp ls | head -1`) is not an error: `print!` would panic.
fn say(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

/// Writes one line to stderr, as `say` does for stdout.
fn tell(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// Prints a success: the data with `--json`, else the text.
fn done(json: bool, data: &Value, text: impl FnOnce(&Value) -> String) -> ExitCode {
    say(&if json { format!("{data}\n") } else { text(data) });
    ExitCode::SUCCESS
}

/// Prints a failure: `{"error":…}` on stdout with `--json`, else `plopp: <message>` on stderr, as plain text
/// (a message can hold a path the user typed, or one Plopp got).
fn failed(json: bool, f: &Fail) -> ExitCode {
    if json {
        say(&format!("{}\n", f.to_json()));
    } else {
        tell(&format!("plopp: {}", text::plain(&f.message)));
    }
    ExitCode::from(f.exit_code())
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn sock() -> Result<PathBuf, Fail> {
    socket_path(std::env::var("PLOPP_SUPPORT").ok(), std::env::var_os("HOME").map(PathBuf::from)).ok_or_else(|| Fail::new("io", "HOME is not set; cannot find Plopp's support folder"))
}

/// `client::call`, but when Plopp does not run: start it, wait for its socket, ask again (once).
fn ask(json: bool, sock: &Path, method: &str, params: Value, wait: Duration) -> Result<Value, Fail> {
    match call(sock, method, params.clone(), wait) {
        Err(f) if f.code == "not_running" => {
            let env = |name| std::env::var(name).ok();
            let starter = start::starter(env("PLOPP_START"), env("PLOPP_SUPPORT"), env("PLOPP_LIBRARY"));
            if starter.is_some() && !json {
                tell("plopp: starting Plopp \u{2026}");
            }
            start_and_wait(starter, sock, START_WAIT)?;
            call(sock, method, params, wait)
        }
        answer => answer,
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    let out = match cli.cmd {
        Cmd::New { name, template } => std::env::current_dir().map_err(Fail::from).and_then(|d| new::new(&d, &name, template)).map(|r| done(json, &r, render::new)),
        Cmd::Validate { bundle } => {
            let report = validate::validate(&bundle);
            say(&if json { format!("{}\n", report.to_json()) } else { render::validate(&report) });
            return if report.ok() { ExitCode::SUCCESS } else { ExitCode::from(EXIT_FAILED) };
        }
        Cmd::Dev { bundle } => run_dev(json, &bundle),
        Cmd::Add { path, replace, keep_both } => add(json, &path, replace, keep_both),
        Cmd::Ls => sock().and_then(|p| ask(json, &p, "ls", json!({}), ANSWER_WAIT)).map(|r| done(json, &r, |r| render::ls(r, now()))),
        Cmd::Open { app } => sock().and_then(|p| ask(json, &p, "open", json!({ "app": app }), ANSWER_WAIT)).map(|r| done(json, &r, render::open)),
        Cmd::Hosts => sock().and_then(|p| ask(json, &p, "hosts", json!({}), ANSWER_WAIT)).map(|r| done(json, &r, render::hosts)),
    };
    out.unwrap_or_else(|f| failed(json, &f))
}

fn add(json: bool, path: &Path, replace: bool, keep_both: bool) -> Result<ExitCode, Fail> {
    let sock = sock()?;
    let path = std::path::absolute(path)?; // Plopp takes only absolute paths
    let Some(text) = path.to_str() else {
        return Err(Fail::new("bad_path", format!("the path {} is not UTF-8 text; Plopp takes only UTF-8 paths", path.display())));
    };
    let mut params = json!({ "path": text });
    if replace {
        params["if_exists"] = json!("replace");
    } else if keep_both {
        params["if_exists"] = json!("keep_both");
    }
    match ask(json, &sock, "add", params, ADD_WAIT) {
        Ok(r) => Ok(done(json, &r, render::add)),
        Err(mut f) if f.code == "exists" && !replace && !keep_both && !json => {
            if flags_help(&sock, &path, f.details.as_ref()) {
                f.message = render::exists(f.details.as_ref().unwrap());
            }
            Err(f)
        }
        Err(f) => Err(f),
    }
}

/// True when `--replace` / `--keep-both` would help with `exists`. They do not when the path is a second
/// folder with the same id right in the library folder: Plopp then asks to remove one of the two.
fn flags_help(sock: &Path, path: &Path, details: Option<&Value>) -> bool {
    let Some(id) = details.and_then(|d| d["id"].as_str()) else { return false };
    let Ok(list) = call(sock, "ls", json!({}), ANSWER_WAIT) else { return false };
    let held = list["apps"].as_array().and_then(|apps| apps.iter().find(|a| a["id"] == id)).and_then(|a| a["path"].as_str()).map(PathBuf::from);
    let parent = |p: &Path| p.canonicalize().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    match held {
        Some(held) => parent(&held) != parent(path),
        None => true,
    }
}

fn run_dev(json: bool, bundle: &Path) -> Result<ExitCode, Fail> {
    let bundle = std::path::absolute(bundle)?;
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        // Before the URL is printed: a Ctrl-C right after it must still remove the temp folder.
        let stop = Stop::new()?;
        let data = tempfile::Builder::new().prefix("plopp-dev-").tempdir()?;
        let dev = dev::start(&bundle, data.path(), dev::browser()).await?;
        let info = json!({ "url": dev.url, "id": dev.meta.id, "name": dev.meta.name, "data_folder": dev.data.display().to_string() });
        let _ = done(json, &info, |i| {
            format!("Serving {} at {}\nData in {} (removed when dev ends). Press Ctrl-C to stop.\n", text::plain(i["name"].as_str().unwrap_or("")), dev.url, dev.data.display())
        });
        stop.wait().await;
        dev.server.stop().await;
        drop(data);
        Ok(ExitCode::SUCCESS)
    })
}

/// Ctrl-C (SIGINT) or SIGTERM ends `dev`.
struct Stop {
    int: tokio::signal::unix::Signal,
    term: tokio::signal::unix::Signal,
}

impl Stop {
    /// Takes both signals from now on (inside the tokio runtime).
    fn new() -> std::io::Result<Self> {
        use tokio::signal::unix::{signal, SignalKind};
        Ok(Self { int: signal(SignalKind::interrupt())?, term: signal(SignalKind::terminate())? })
    }

    async fn wait(mut self) {
        tokio::select! {
            _ = self.int.recv() => {}
            _ = self.term.recv() => {}
        }
    }
}
