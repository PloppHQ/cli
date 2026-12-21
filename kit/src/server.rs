use crate::files::{Files, FilesError};
use crate::manifest::{AppMeta, FolderDecl};
use crate::store::{Change, Op, Source, Store};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{header, Method, StatusCode, Uri},
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post, put},
    Json, Router,
};
use futures_util::future::BoxFuture;
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast::error::RecvError, watch};

/// Largest request body (storage batch or file write); larger bodies get 413. There is no storage
/// quota; this is the only limit, and the shim refuses a value that cannot fit (same number).
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

const SHIM: &str = include_str!("../js/shim.js");

/// The script Plopp's window runs at the start of every document in every frame, so frames an app
/// makes on its own origin use the app's store from their first script on (see the file).
pub const CHILD_FRAME_JS: &str = include_str!("../js/child-frame.js");

/// Shows the native folder dialog for a folder declared in `plopp.json`, stores the grant
/// (settings.json) and returns the chosen folder; `None` when the user cancels.
pub type Picker = Arc<dyn Fn(&FolderDecl) -> Option<PathBuf> + Send + Sync>;

/// Opens a link in the user's default browser or mail program. It gets only links that `outside_url` let through.
pub type UrlOpener = Arc<dyn Fn(&str) + Send + Sync>;

/// Longest link an app can have opened.
pub const MAX_URL_CHARS: usize = 4096;

/// How many links one app can have opened in `LINK_WINDOW`. More requests get 429 and
/// open nothing: a page must not flood the user with browser tabs or mail windows.
pub const MAX_LINKS: usize = 10;
pub const LINK_WINDOW: Duration = Duration::from_secs(10);

/// A link that Plopp opens outside: `http:`, `https:` or `mailto:`, in its normal form.
/// `None` for every other scheme (`file:`, `javascript:`, `plopp:`, other apps' schemes …), for text
/// that is not an absolute link, for a web link without a host and for a link over `MAX_URL_CHARS`.
pub fn outside_url(raw: &str) -> Option<String> {
    if raw.chars().count() > MAX_URL_CHARS {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    match url.scheme() {
        "http" | "https" if url.host_str().is_some_and(|h| !h.is_empty()) => Some(String::from(url)),
        "mailto" => Some(String::from(url)),
        _ => None,
    }
    // Encoding can make the link longer than the text was; the opener gets the encoded form.
    .filter(|u| u.chars().count() <= MAX_URL_CHARS)
}

/// The times of the links one app had opened in the last `window`; one per app server.
/// The time is passed in, so the tests need no clock.
pub struct LinkLimit {
    max: usize,
    window: Duration,
    times: VecDeque<Instant>,
}

impl LinkLimit {
    pub fn new(max: usize, window: Duration) -> Self {
        Self { max, window, times: VecDeque::new() }
    }

    /// True when one more link can be opened at `now`; then it counts. A refused link does not count.
    pub fn allow(&mut self, now: Instant) -> bool {
        while self.times.front().is_some_and(|t| now.duration_since(*t) >= self.window) {
            self.times.pop_front();
        }
        if self.times.len() >= self.max {
            return false;
        }
        self.times.push_back(now);
        true
    }
}

/// Everything one app's server needs.
pub struct AppConfig {
    pub meta: AppMeta,
    /// `plopp.app.host`, e.g. "This Mac", or the name of the host a remote app is on.
    pub host: String,
    /// Per-session secret, one per app server; use `new_token()`.
    pub token: String,
    /// Links open on this Mac, also for a remote app: the user sits here.
    pub opener: UrlOpener,
    pub backend: Backend,
}

/// Where the app's pages, storage and files are: on this Mac, or where the program that uses this crate says.
pub enum Backend {
    Local(Local),
    Custom(Box<dyn CustomBackend>),
}

/// Answers the requests of an app whose bundle and data are not on this Mac's disk.
///
/// What the server has checked before each call: the `Host` header (every call); the token (every call except
/// `page`, which has none: the app's pages are loaded without it); a folder that the app's manifest declares
/// (`pick` only); the body limit (bodies over `MAX_BODY_BYTES` never arrive). The paths are NOT checked: `rel`
/// (decoded) and the `path` of `files` are raw. They can hold `..`, `//` or `@<folder-id>/...`, so the backend
/// must refuse whatever leaves the app's bundle or file area.
///
/// A page answer must hold the SDK (`inject`, `boot_script`). `stop` turns true when the server stops: a long
/// answer must end then.
pub trait CustomBackend: Send + Sync {
    /// A page or file of the bundle; `rel` is the decoded path and starts with `/`.
    fn page<'a>(&'a self, cfg: &'a AppConfig, uri: &'a Uri, rel: &'a str) -> BoxFuture<'a, Response>;
    /// A batch of storage writes of the frame `client`.
    fn kv_write<'a>(&'a self, client: &'a str, ops: &'a [Op]) -> BoxFuture<'a, Response>;
    /// The frame's event stream after the revision `since`.
    fn events<'a>(&'a self, since: u64, client: &'a str, stop: watch::Receiver<bool>) -> BoxFuture<'a, Response>;
    /// `plopp.files`: `op` is `list`, `read`, `write` or `remove`.
    fn files<'a>(&'a self, method: Method, op: &'a str, path: &'a str, body: Bytes) -> BoxFuture<'a, Response>;
    /// `plopp.files.pick` for a folder that the app's manifest declares.
    fn pick<'a>(&'a self, app: &'a str, folder: FolderDecl, stop: watch::Receiver<bool>) -> BoxFuture<'a, Response>;
}

/// An app of this Mac's library. The caller owns `store` and `files` (one each per app), so other
/// parts of Plopp (other Macs, Get Info) use the same instances.
pub struct Local {
    pub bundle: PathBuf,
    pub store: Arc<Store>,
    pub files: Arc<Files>,
    pub picker: Picker,
}

#[derive(Clone)]
struct Ctx {
    cfg: Arc<AppConfig>,
    host: String,
    stop: watch::Receiver<bool>,
    /// The links this app had opened; shared by all requests to this server.
    links: Arc<Mutex<LinkLimit>>,
}

/// One app served on `http://127.0.0.1:<port>`. Dropping it also stops the server.
pub struct AppServer {
    pub port: u16,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl AppServer {
    /// Binds a free port on 127.0.0.1 and serves the app. Must be called inside a Tokio runtime.
    pub async fn start(cfg: AppConfig) -> std::io::Result<AppServer> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let (stop, done) = watch::channel(false);
        let app = router(Arc::new(cfg), port, done.clone());
        // No header deadline and no connection limit: only this Mac reaches 127.0.0.1, and WebKit keeps
        // its connections as it likes. The loop's bounded stop is what counts here (app_close).
        let limits = crate::serve::Limits { header_read: None, per_peer: usize::MAX, total: usize::MAX };
        let task = crate::serve::spawn(listener, app, limits, done);
        Ok(AppServer { port, stop, task })
    }
    /// Ends open event streams, stops the server and waits until the port is closed. Open requests get at
    /// most `serve::STOP_WAIT` to finish, then their connections are cut (a client that holds half a
    /// request, or a remote file still streaming, cannot make app_close hang).
    pub async fn stop(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}

/// A per-session secret: 32 random bytes as hex.
pub fn new_token() -> String {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("system random source");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Constant-time string compare.
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn router(cfg: Arc<AppConfig>, port: u16, stop: watch::Receiver<bool>) -> Router {
    let links = Arc::new(Mutex::new(LinkLimit::new(MAX_LINKS, LINK_WINDOW)));
    let ctx = Ctx { cfg, host: format!("127.0.0.1:{port}"), stop, links };
    Router::new()
        .merge(api(ctx.clone()))
        .fallback(page)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(ctx.clone(), check_host))
        .with_state(ctx)
}

/// Every `/__plopp/` endpoint; all of them need the token. Unknown `/__plopp/` paths fall to `page` (404).
fn api(ctx: Ctx) -> Router<Ctx> {
    Router::new()
        .route("/__plopp/kv", post(kv_write))
        .route("/__plopp/events", get(events))
        .route("/__plopp/files/list", get(files_list))
        .route("/__plopp/files/read", get(files_read))
        .route("/__plopp/files/write", put(files_write))
        .route("/__plopp/files/remove", post(files_remove))
        .route("/__plopp/files/pick", post(files_pick))
        .route("/__plopp/open", post(open_outside))
        .route_layer(middleware::from_fn_with_state(ctx, require_token))
}

/// Refuses every request whose `Host` is not exactly `127.0.0.1:<port>` (DNS rebinding).
async fn check_host(State(ctx): State<Ctx>, req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok());
    if host != Some(ctx.host.as_str()) {
        return (StatusCode::MISDIRECTED_REQUEST, "wrong host").into_response();
    }
    next.run(req).await
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

/// Token from the `x-plopp-token` header; on the event stream also from `?token=` (EventSource cannot
/// set headers).
async fn require_token(State(ctx): State<Ctx>, req: Request, next: Next) -> Response {
    let header = req.headers().get("x-plopp-token").and_then(|v| v.to_str().ok()).map(str::to_owned);
    let query = if req.uri().path() == "/__plopp/events" { Query::<TokenQuery>::try_from_uri(req.uri()).ok().and_then(|q| q.0.token) } else { None };
    match header.or(query) {
        Some(t) if same(&t, &ctx.cfg.token) => next.run(req).await,
        _ => StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn page(State(ctx): State<Ctx>, method: Method, uri: Uri) -> Response {
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let Ok(rel) = percent_decode_str(uri.path()).decode_utf8() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if rel == "/__plopp" || rel.starts_with("/__plopp/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match &ctx.cfg.backend {
        Backend::Local(local) => local_page(&ctx.cfg, local, &uri, &rel).await,
        Backend::Custom(custom) => custom.page(&ctx.cfg, &uri, &rel).await,
    }
}

async fn local_page(cfg: &AppConfig, local: &Local, uri: &Uri, rel: &str) -> Response {
    let Some((path, folder)) = bundle_file(&local.bundle, rel) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if folder && !rel.ends_with('/') {
        return to_folder(uri);
    }
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let ct = mime(&path);
    if !ct.starts_with("text/html") {
        return served(ct, bytes);
    }
    match local.store.snapshot() {
        Ok((rev, snapshot)) => served(ct, inject(&String::from_utf8_lossy(&bytes), &boot_script(cfg, rev, &snapshot)).into_bytes()),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// `/sub` → `/sub/` for a folder, so its page's relative links work. One leading slash only: `//name`
/// would be a link to another host.
pub fn to_folder(uri: &Uri) -> Response {
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    let to = format!("/{}/{query}", uri.path().trim_start_matches('/'));
    (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, to)]).into_response()
}

/// A bundle file with the headers every app page and file gets.
pub fn served(ct: &'static str, body: impl Into<axum::body::Body>) -> Response {
    ([(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, "no-store"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")], body.into()).into_response()
}

/// The file under `root` for a decoded URL path, and whether the path named a folder. `None` for `..`,
/// symlinks leaving the bundle and missing files. A folder serves its `index.html`.
pub fn bundle_file(root: &Path, rel: &str) -> Option<(PathBuf, bool)> {
    let root = root.canonicalize().ok()?;
    let mut p = root.clone();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            s => p.push(s),
        }
    }
    let mut real = p.canonicalize().ok()?;
    let folder = real.is_dir();
    if folder {
        real = real.join("index.html").canonicalize().ok()?;
    }
    real.starts_with(&root).then_some((real, folder))
}

pub fn mime(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "txt" | "md" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}

/// `<script>window.__PLOPP__={token, app, rev, snapshot};\n<shim></script>`.
pub fn boot_script(cfg: &AppConfig, rev: u64, snapshot: &BTreeMap<String, String>) -> String {
    let boot = serde_json::json!({
        "token": cfg.token,
        "app": { "id": cfg.meta.id, "name": cfg.meta.name, "version": cfg.meta.version, "host": cfg.host, "mode": "app" },
        "rev": rev,
        "snapshot": snapshot,
    });
    format!("<script>window.__PLOPP__={};\n{SHIM}</script>", escape_json(&boot.to_string()))
}

/// Makes JSON safe inside a `<script>` element: `<`, `>`, `&`, U+2028 and U+2029 become `\uXXXX`
/// They can only occur inside JSON strings, where the escape means the same.
fn escape_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

/// Puts `boot` right after the `<head>` tag. Without one: after `<html …>`, else after `<!doctype …>`,
/// else at the start. The parser then makes it the first child of the (implied) head, and a doctype
/// stays first, so the page keeps standards mode. Only the document prologue is searched, so tags in
/// comments, scripts or the body do not count.
pub fn inject(html: &str, boot: &str) -> String {
    let p = prologue(html);
    let at = ["head", "html", "!doctype"].into_iter().find_map(|n| open_tag_end(&p, n)).unwrap_or(0);
    format!("{}{}{}", &html[..at], boot, &html[at..])
}

/// `html` ASCII-lowercased, with comment contents blanked, up to the first tag that starts content
/// (`<script`, `<style`, `<template`, `<textarea`, `<title`, `<noscript`, `<body`). Byte offsets match `html`.
fn prologue(html: &str) -> Vec<u8> {
    let mut b = html.as_bytes().to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = find(&b, b"<!--", from) {
        let end = find(&b, b"-->", i + 4).unwrap_or(b.len());
        b[i + 4..end].fill(b' ');
        from = end;
    }
    let content = ["script", "style", "template", "textarea", "title", "noscript", "body"];
    let cut = content.into_iter().filter_map(|n| tag_start(&b, n)).min().unwrap_or(b.len());
    b.truncate(cut);
    b
}

/// Byte offset of the first `<name>` / `<name …>` tag in lowercase `b`. `<header>` does not count as `<head>`.
fn tag_start(b: &[u8], name: &str) -> Option<usize> {
    let pat = format!("<{name}");
    let mut from = 0;
    while let Some(i) = find(b, pat.as_bytes(), from) {
        from = i + pat.len();
        if let Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/') = b.get(from) {
            return Some(i);
        }
    }
    None
}

/// Byte offset just after the first `<name>` / `<name …>` tag in lowercase `b`.
fn open_tag_end(b: &[u8], name: &str) -> Option<usize> {
    let after = tag_start(b, name)? + name.len() + 1;
    find(b, b">", after).map(|k| k + 1)
}

fn find(hay: &[u8], pat: &[u8], from: usize) -> Option<usize> {
    hay.get(from..)?.windows(pat.len()).position(|w| w == pat).map(|i| from + i)
}

#[derive(Deserialize)]
struct KvBatch {
    client: String,
    source: Source,
    ops: Vec<Op>,
}

async fn kv_write(State(ctx): State<Ctx>, Json(b): Json<KvBatch>) -> Response {
    let local = match &ctx.cfg.backend {
        Backend::Local(local) => local,
        // The host gives the write its own source (`host`).
        Backend::Custom(custom) => return custom.kv_write(&b.client, &b.ops).await,
    };
    match local.store.apply(&b.client, b.source, &b.ops) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
struct EventsQuery {
    since: Option<u64>,
    /// The frame's client id; its snapshot tells the frame's last write it contains.
    #[serde(default)]
    client: String,
}

/// `{ rev, seq, data }`: `seq` is the last write of `client` the data contains.
fn snapshot_event(store: &Store, client: &str) -> Option<(Event, u64)> {
    let (rev, seq, data) = store.snapshot_for(client).ok()?;
    let json = serde_json::json!({ "rev": rev, "seq": seq, "data": data }).to_string();
    Some((Event::default().event("snapshot").data(json), rev))
}

fn change_event(c: &Change) -> Event {
    Event::default().event("change").data(serde_json::to_string(c).unwrap())
}

/// Server-sent events for one frame: a `snapshot` first when the frame's revision (`since`) is not the
/// store's, then every `change` after it. A frame that falls behind gets a new `snapshot`.
async fn events(State(ctx): State<Ctx>, Query(q): Query<EventsQuery>) -> Response {
    match &ctx.cfg.backend {
        Backend::Local(local) => Sse::new(store_events(&local.store, q.since.unwrap_or(0), q.client, ctx.stop.clone())).keep_alive(KeepAlive::default()).into_response(),
        Backend::Custom(custom) => custom.events(q.since.unwrap_or(0), &q.client, ctx.stop.clone()).await,
    }
}

/// The event stream of one store for one client (`/__plopp/events`, or a stream a program that uses this crate
/// serves itself from a store): a `snapshot` first when `since` is not the store's revision, then every
/// `change` after it, and a new `snapshot` when the reader fell behind. It ends when `stop` turns true,
/// and when the store is closed (the stream holds the store weakly, so the app's Trash ends it).
pub fn store_events(store: &Arc<Store>, since: u64, client: String, stop: watch::Receiver<bool>) -> impl futures_util::Stream<Item = Result<Event, Infallible>> {
    let rx = store.subscribe(); // before reading the revision, so no change is missed
    let behind = store.rev() != since;
    let first = if behind { snapshot_event(store, &client) } else { None };
    // Without its snapshot the frame would miss changes, so the stream ends and the browser reconnects.
    let failed = behind && first.is_none();
    let last = first.as_ref().map_or(since, |(_, rev)| *rev);
    let store = Arc::downgrade(store);
    futures_util::stream::unfold((rx, stop, last, first), move |(mut rx, mut stop, last, first)| {
        let store = store.clone();
        let client = client.clone();
        async move {
            if failed {
                return None;
            }
            if let Some((event, rev)) = first {
                return Some((Ok(event), (rx, stop, rev, None)));
            }
            loop {
                if *stop.borrow() {
                    return None;
                }
                tokio::select! {
                    _ = stop.changed() => return None,
                    r = rx.recv() => match r {
                        Ok(c) if c.rev <= last => continue,
                        Ok(c) => return Some((Ok(change_event(&c)), (rx, stop, c.rev, None))),
                        Err(RecvError::Lagged(_)) => {
                            let (event, rev) = snapshot_event(&*store.upgrade()?, &client)?;
                            return Some((Ok(event), (rx, stop, rev, None)));
                        }
                        Err(RecvError::Closed) => return None,
                    },
                }
            }
        }
    })
}

#[derive(Deserialize)]
struct PathQuery {
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
struct FolderQuery {
    folder: String,
}

fn files_error(e: FilesError) -> Response {
    (files_status(&e), e.to_string()).into_response()
}

/// The HTTP status of a `plopp.files` error; a program that uses this crate can answer its own file requests the same way.
pub fn files_status(e: &FilesError) -> StatusCode {
    match e {
        FilesError::Outside(_) | FilesError::NotGranted(_) | FilesError::Protected(_) => StatusCode::FORBIDDEN,
        FilesError::IsRoot => StatusCode::BAD_REQUEST,
        FilesError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        FilesError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// The app's `plopp.files` on this Mac; `None` with a custom backend.
fn local_files(ctx: &Ctx) -> Option<&Arc<Files>> {
    match &ctx.cfg.backend {
        Backend::Local(local) => Some(&local.files),
        Backend::Custom(_) => None,
    }
}

fn custom(ctx: &Ctx) -> &dyn CustomBackend {
    match &ctx.cfg.backend {
        Backend::Custom(custom) => custom.as_ref(),
        Backend::Local(_) => unreachable!("only called when local_files is None"),
    }
}

async fn files_list(State(ctx): State<Ctx>, Query(q): Query<PathQuery>) -> Response {
    let Some(files) = local_files(&ctx) else { return custom(&ctx).files(Method::GET, "list", &q.path, Bytes::new()).await };
    match files.list(&q.path) {
        Ok(entries) => Json(entries).into_response(),
        Err(e) => files_error(e),
    }
}

async fn files_read(State(ctx): State<Ctx>, Query(q): Query<PathQuery>) -> Response {
    let Some(files) = local_files(&ctx) else { return custom(&ctx).files(Method::GET, "read", &q.path, Bytes::new()).await };
    match files.read(&q.path) {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response(),
        Err(e) => files_error(e),
    }
}

async fn files_write(State(ctx): State<Ctx>, Query(q): Query<PathQuery>, body: Bytes) -> Response {
    let Some(files) = local_files(&ctx) else { return custom(&ctx).files(Method::PUT, "write", &q.path, body).await };
    match files.write(&q.path, &body) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => files_error(e),
    }
}

async fn files_remove(State(ctx): State<Ctx>, Query(q): Query<PathQuery>) -> Response {
    let Some(files) = local_files(&ctx) else { return custom(&ctx).files(Method::POST, "remove", &q.path, Bytes::new()).await };
    match files.remove(&q.path) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => files_error(e),
    }
}

/// `plopp.files.pick(folderId)`: only folders declared in `plopp.json`; the picker runs off the async threads.
async fn files_pick(State(ctx): State<Ctx>, Query(q): Query<FolderQuery>) -> Response {
    let Some(decl) = ctx.cfg.meta.folders.iter().find(|f| f.id == q.folder).cloned() else {
        return (StatusCode::NOT_FOUND, "the folder is not declared in plopp.json").into_response();
    };
    let local = match &ctx.cfg.backend {
        Backend::Local(local) => local,
        Backend::Custom(custom) => return custom.pick(&ctx.cfg.meta.name, decl, ctx.stop.clone()).await,
    };
    let picker = local.picker.clone();
    let asking = tokio::task::spawn_blocking(move || picker(&decl));
    // The question can wait minutes for the user. When the server stops (the app's tab closed), this request
    // ends with "no", so `AppServer::stop` does not wait for it; the picker goes on, and the user's answer
    // still counts for the next open.
    let mut stop = ctx.stop.clone();
    let picked = tokio::select! {
        picked = asking => picked.ok().flatten(),
        _ = stop.wait_for(|s| *s) => None,
    };
    match picked {
        Some(path) => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            local.files.grant(&q.folder, path);
            Json(serde_json::json!({ "granted": true, "name": name })).into_response()
        }
        None => Json(serde_json::json!({ "granted": false })).into_response(),
    }
}

#[derive(Deserialize)]
struct OpenBody {
    url: String,
}

/// A click on a link to another website. The page is not trusted: the link is checked here
/// again, and the app can have at most `MAX_LINKS` links opened in `LINK_WINDOW`.
async fn open_outside(State(ctx): State<Ctx>, Json(body): Json<OpenBody>) -> Response {
    let Some(url) = outside_url(&body.url) else {
        return (StatusCode::BAD_REQUEST, "Plopp opens only http:, https: and mailto: links").into_response();
    };
    // The lock is let go in this statement: it is never held while the opener runs.
    let allowed = ctx.links.lock().unwrap().allow(Instant::now());
    if !allowed {
        let text = format!("Plopp opens at most {MAX_LINKS} links in {} seconds for one app", LINK_WINDOW.as_secs());
        return (StatusCode::TOO_MANY_REQUESTS, text).into_response();
    }
    let opener = ctx.cfg.opener.clone();
    // The opener starts a program; that must not hold up an async thread.
    if let Err(e) = tokio::task::spawn_blocking(move || opener(&url)).await {
        eprintln!("plopp: opener failed: {e}");
        return (StatusCode::INTERNAL_SERVER_ERROR, "Plopp could not open the link").into_response();
    }
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Op, Source};
    use axum::body::{Body, BodyDataStream};
    use axum::http::HeaderMap;
    use serde_json::json;
    use std::collections::HashMap;
    use std::time::Duration;
    use tower::ServiceExt;

    const HOST: &str = "127.0.0.1:4000";

    fn no_picker() -> Picker {
        Arc::new(|_: &FolderDecl| -> Option<PathBuf> { None })
    }

    /// A bundle with pages, a script, a subfolder and a symlink to a secret file next to the bundle.
    fn config(dir: &Path, picker: Picker) -> AppConfig {
        let bundle = dir.join("Todo.plppx");
        std::fs::create_dir_all(bundle.join("sub")).unwrap();
        std::fs::write(bundle.join("index.html"), "<!doctype html><html><head><title>Todo</title></head><body>ok</body></html>").unwrap();
        std::fs::write(bundle.join("page2.html"), "<p>second page</p>").unwrap();
        std::fs::write(bundle.join("app.js"), "console.log(1)").unwrap();
        std::fs::write(bundle.join("sub/index.html"), "<head></head>sub").unwrap();
        std::fs::write(dir.join("secret.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(dir.join("secret.txt"), bundle.join("link.txt")).unwrap();
        let meta = AppMeta {
            id: "com.x.todo".into(),
            name: "Todo".into(),
            description: String::new(),
            version: Some("1.0".into()),
            icon: None,
            actions: vec![],
            widgets: vec![],
            folders: vec![FolderDecl { id: "exports".into(), reason: "CSV".into() }],
            website: None,
        };
        AppConfig {
            meta,
            host: "This Mac".into(),
            token: "tok".into(),
            opener: Arc::new(|_: &str| {}),
            backend: Backend::Local(Local {
                bundle,
                store: Arc::new(Store::open_in_memory().unwrap()),
                files: Arc::new(Files::new(dir.join("data/files"), HashMap::new())),
                picker,
            }),
        }
    }

    struct Fixture {
        _t: tempfile::TempDir,
        cfg: Arc<AppConfig>,
        app: Router,
        stop: watch::Sender<bool>,
    }

    impl Fixture {
        fn local(&self) -> &Local {
            match &self.cfg.backend {
                Backend::Local(local) => local,
                Backend::Custom(_) => panic!("a local fixture"),
            }
        }
    }

    fn fixture_with(picker: Picker) -> Fixture {
        let t = tempfile::tempdir().unwrap();
        let cfg = Arc::new(config(t.path(), picker));
        let (stop, rx) = watch::channel(false);
        Fixture { app: router(cfg.clone(), 4000, rx), cfg, _t: t, stop }
    }

    fn fixture() -> Fixture {
        fixture_with(no_picker())
    }

    /// A fixture whose opener writes down the links it gets instead of opening them.
    fn fixture_opening() -> (Fixture, Arc<std::sync::Mutex<Vec<String>>>) {
        let t = tempfile::tempdir().unwrap();
        let opened = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = opened.clone();
        let opener: UrlOpener = Arc::new(move |url: &str| seen.lock().unwrap().push(url.to_string()));
        let cfg = Arc::new(AppConfig { opener, ..config(t.path(), no_picker()) });
        let (stop, rx) = watch::channel(false);
        (Fixture { app: router(cfg.clone(), 4000, rx), cfg, _t: t, stop }, opened)
    }

    fn open_req(url: &str, token: Option<&str>) -> Request {
        let mut r = req("POST", "/__plopp/open", token, Body::from(json!({ "url": url }).to_string()));
        r.headers_mut().insert("content-type", "application/json".parse().unwrap());
        r
    }

    fn req(method: &str, uri: &str, token: Option<&str>, body: Body) -> Request {
        let mut b = Request::builder().method(method).uri(uri).header("host", HOST);
        if let Some(t) = token {
            b = b.header("x-plopp-token", t);
        }
        b.body(body).unwrap()
    }

    async fn send(app: &Router, r: Request) -> (StatusCode, HeaderMap, String) {
        let res = app.clone().oneshot(r).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn raw_get(port: u16, host: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    }

    #[test]
    fn inject_goes_right_after_the_head_tag() {
        assert_eq!(
            inject(r#"<!DOCTYPE html><html><HEAD lang="en"><title>x</title></HEAD></html>"#, "<s>"),
            r#"<!DOCTYPE html><html><HEAD lang="en"><s><title>x</title></HEAD></html>"#
        );
        assert_eq!(inject("<header>h</header><head><title>x</title></head>", "<s>"), "<header>h</header><head><s><title>x</title></head>");
    }

    #[test]
    fn inject_without_head_keeps_doctype_first() {
        assert_eq!(inject("<!doctype html>\n<title>x</title>", "<s>"), "<!doctype html><s>\n<title>x</title>");
        assert_eq!(inject("<!doctype html><html lang=en><body>b", "<s>"), "<!doctype html><html lang=en><s><body>b");
        assert_eq!(inject("<header>only</header>", "<s>"), "<s><header>only</header>");
        assert_eq!(inject("<p>hi</p>", "<s>"), "<s><p>hi</p>");
    }

    #[test]
    fn inject_ignores_tags_in_scripts_and_comments() {
        assert_eq!(
            inject("<!doctype html><p>x</p><script>w.document.write('<html><head></head>')</script>", "<s>"),
            "<!doctype html><s><p>x</p><script>w.document.write('<html><head></head>')</script>"
        );
        assert_eq!(inject("<!-- <head> -->\n<!doctype html><title>t</title>", "<s>"), "<!-- <head> -->\n<!doctype html><s><title>t</title>");
        assert_eq!(inject("<!-- é <head> -->ü<html><p>", "<s>"), "<!-- é <head> -->ü<html><s><p>");
    }

    #[test]
    fn boot_data_cannot_break_out_of_the_script() {
        let f = fixture();
        let nasty = "</script><!--<script>&amp;\u{2028}";
        f.local().store.apply("seed", Source::Cli, &[Op { seq: 1, key: "k<>".into(), value: Some(nasty.into()) }]).unwrap();
        let (rev, snapshot) = f.local().store.snapshot().unwrap();
        let boot = boot_script(&f.cfg, rev, &snapshot);
        let json = boot.strip_prefix("<script>window.__PLOPP__=").unwrap().split(";\n").next().unwrap();
        for bad in ['<', '>', '&', '\u{2028}'] {
            assert!(!json.contains(bad), "{bad:?} in boot data");
        }
        let v: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(v["snapshot"]["k<>"], nasty);
        assert_eq!((v["token"].clone(), v["rev"].clone()), (json!("tok"), json!(1)));
        assert_eq!(v["app"], json!({"id": "com.x.todo", "name": "Todo", "version": "1.0", "host": "This Mac", "mode": "app"}));
        assert_eq!(boot.matches("</script>").count(), 1);
    }

    #[test]
    fn the_shim_is_safe_inside_a_script_element() {
        let s = SHIM.to_ascii_lowercase();
        assert!(!s.contains("</script") && !s.contains("<!--"));
    }

    #[test]
    fn the_shim_uses_the_server_body_limit() {
        assert_eq!(MAX_BODY_BYTES, 32 * 1024 * 1024);
        assert!(SHIM.contains("const MAX_BODY_BYTES = 32 * 1024 * 1024;"));
    }

    #[tokio::test]
    async fn pages_get_the_boot_script_first_in_head() {
        let f = fixture();
        let (status, headers, body) = send(&f.app, req("GET", "/", None, Body::empty())).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.starts_with("<!doctype html><html><head><script>window.__PLOPP__="), "{body}");
        assert!(body.contains("<title>Todo</title>"));
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(headers["content-type"], "text/html; charset=utf-8");
        let (_, _, page2) = send(&f.app, req("GET", "/page2.html", None, Body::empty())).await;
        assert!(page2.starts_with("<script>window.__PLOPP__="), "other bundle pages get the store too");
        let (_, _, sub) = send(&f.app, req("GET", "/sub/", None, Body::empty())).await;
        assert!(sub.starts_with("<head><script>"), "folders serve their index.html");
        let (status, headers, js) = send(&f.app, req("GET", "/app.js", None, Body::empty())).await;
        assert_eq!((status, js.as_str()), (StatusCode::OK, "console.log(1)"));
        assert_eq!(headers["content-type"], "text/javascript; charset=utf-8");
    }

    #[tokio::test]
    async fn folder_urls_redirect_to_a_trailing_slash() {
        let f = fixture();
        let (status, headers, _) = send(&f.app, req("GET", "/sub", None, Body::empty())).await;
        assert_eq!((status, headers.get("location").map(|v| v.to_str().unwrap())), (StatusCode::MOVED_PERMANENTLY, Some("/sub/")));
        let (status, headers, _) = send(&f.app, req("GET", "/sub?a=1&b", None, Body::empty())).await;
        assert_eq!((status, headers.get("location").map(|v| v.to_str().unwrap())), (StatusCode::MOVED_PERMANENTLY, Some("/sub/?a=1&b")));
        let (status, _, body) = send(&f.app, req("GET", "/sub/", None, Body::empty())).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.starts_with("<head><script>"));
        let wrong = Request::builder().uri("/sub").header("host", "evil.example:4000").body(Body::empty()).unwrap();
        assert_eq!(send(&f.app, wrong).await.0, StatusCode::MISDIRECTED_REQUEST);
    }

    #[tokio::test]
    async fn other_hosts_are_refused() {
        let f = fixture();
        for host in [Some("evil.example:4000"), Some("localhost:4000"), Some("127.0.0.1:4001"), Some("127.0.0.1"), None] {
            let mut b = Request::builder().uri("/");
            if let Some(h) = host {
                b = b.header("host", h);
            }
            let (status, _, body) = send(&f.app, b.body(Body::empty()).unwrap()).await;
            assert_eq!(status, StatusCode::MISDIRECTED_REQUEST, "{host:?}");
            assert!(!body.contains("__PLOPP__"));
        }
    }

    #[tokio::test]
    async fn there_is_no_debug_or_unknown_plopp_endpoint() {
        let f = fixture();
        for uri in ["/__plopp/debug/kv", "/__plopp", "/__plopp/", "/%5F%5Fplopp/debug/kv"] {
            let (status, _, _) = send(&f.app, req("GET", uri, Some("tok"), Body::empty())).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        }
    }

    #[tokio::test]
    async fn paths_cannot_leave_the_bundle() {
        let f = fixture();
        for uri in ["/../secret.txt", "/..%2Fsecret.txt", "/%2e%2e/secret.txt", "/sub/..%2F..%2Fsecret.txt", "/link.txt", "/missing.html"] {
            let (status, _, body) = send(&f.app, req("GET", uri, None, Body::empty())).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
            assert!(!body.contains("secret"));
        }
        let (status, _, _) = send(&f.app, req("POST", "/", None, Body::empty())).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn start_serves_on_loopback_and_stop_closes_the_port() {
        let t = tempfile::tempdir().unwrap();
        let server = AppServer::start(config(t.path(), no_picker())).await.unwrap();
        let port = server.port;
        let ok = raw_get(port, &format!("127.0.0.1:{port}")).await;
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        assert!(ok.contains("window.__PLOPP__="));
        let evil = raw_get(port, &format!("evil.example:{port}")).await;
        assert!(evil.starts_with("HTTP/1.1 421"), "{evil}");
        server.stop().await;
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err());
    }

    #[tokio::test]
    async fn stop_does_not_wait_for_a_client_that_holds_half_a_request() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let t = tempfile::tempdir().unwrap();
        let server = AppServer::start(config(t.path(), no_picker())).await.unwrap();
        let port = server.port;
        let mut held = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        held.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = std::time::Instant::now();
        tokio::time::timeout(Duration::from_secs(5), server.stop()).await.expect("app_close would hang");
        assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
        let _ = held.write_all(format!("Host: 127.0.0.1:{port}\r\n\r\n").as_bytes()).await;
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(1), held.read_to_end(&mut out)).await.expect("the connection is cut");
        assert!(!String::from_utf8_lossy(&out).contains("200 OK"));
    }

    #[test]
    fn tokens_are_random_hex_and_compared_in_full() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        assert!(same(&a, &a.clone()) && !same(&a, &b) && !same(&a, "short"));
    }

    fn kv(ops: serde_json::Value, client: &str) -> Body {
        Body::from(json!({"client": client, "source": "tab", "ops": ops}).to_string())
    }

    fn post_kv(body: Body, token: Option<&str>) -> Request {
        let mut r = req("POST", "/__plopp/kv", token, body);
        r.headers_mut().insert("content-type", "application/json".parse().unwrap());
        r
    }

    async fn open_events(f: &Fixture, since: u64) -> BodyDataStream {
        open_events_at(f, &format!("/__plopp/events?token=tok&since={since}")).await
    }

    async fn open_events_at(f: &Fixture, uri: &str) -> BodyDataStream {
        let res = f.app.clone().oneshot(req("GET", uri, None, Body::empty())).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["content-type"], "text/event-stream");
        res.into_body().into_data_stream()
    }

    /// The next event as (name, JSON data); `None` when the stream ended.
    async fn next_event(s: &mut BodyDataStream) -> Option<(String, serde_json::Value)> {
        use futures_util::StreamExt;
        let mut text = String::new();
        while !text.contains("\n\n") {
            let chunk = tokio::time::timeout(Duration::from_secs(2), s.next()).await.expect("no event within 2 s")?.unwrap();
            text.push_str(std::str::from_utf8(&chunk).unwrap());
        }
        let name = text.lines().find_map(|l| l.strip_prefix("event: ")).unwrap().to_string();
        let data = text.lines().find_map(|l| l.strip_prefix("data: ")).unwrap();
        Some((name, serde_json::from_str(data).unwrap()))
    }

    #[tokio::test]
    async fn api_needs_the_token_and_the_right_host() {
        let f = fixture();
        for token in [None, Some("wrong"), Some("tok-but-longer")] {
            assert_eq!(send(&f.app, post_kv(kv(json!([]), "c"), token)).await.0, StatusCode::UNAUTHORIZED);
            assert_eq!(send(&f.app, req("GET", "/__plopp/events?since=0", token, Body::empty())).await.0, StatusCode::UNAUTHORIZED);
        }
        assert_eq!(send(&f.app, req("GET", "/__plopp/events?token=wrong", None, Body::empty())).await.0, StatusCode::UNAUTHORIZED);
        let mut r = post_kv(kv(json!([{"seq": 1, "key": "a", "value": "1"}]), "c"), Some("tok"));
        r.headers_mut().insert("host", "evil.example:4000".parse().unwrap());
        assert_eq!(send(&f.app, r).await.0, StatusCode::MISDIRECTED_REQUEST);
        assert_eq!(f.local().store.rev(), 0);
    }

    #[tokio::test]
    async fn kv_batches_apply_in_order_once() {
        let f = fixture();
        let ops = json!([{"seq": 1, "key": "a", "value": "1"}, {"seq": 2, "key": "a", "value": "2"}, {"seq": 3, "key": "b", "value": null}]);
        assert_eq!(send(&f.app, post_kv(kv(ops.clone(), "c"), Some("tok"))).await.0, StatusCode::NO_CONTENT);
        assert_eq!(send(&f.app, post_kv(kv(ops, "c"), Some("tok"))).await.0, StatusCode::NO_CONTENT);
        let (rev, data) = f.local().store.snapshot().unwrap();
        assert_eq!((rev, data.get("a").map(String::as_str), data.get("b")), (1, Some("2"), None));
    }

    #[tokio::test]
    async fn kv_has_no_quota_but_refuses_bodies_over_the_limit() {
        let f = fixture();
        let big = "x".repeat(20 * 1024 * 1024);
        let (s, _, _) = send(&f.app, post_kv(kv(json!([{"seq": 1, "key": "big", "value": big}]), "c"), Some("tok"))).await;
        assert_eq!(s, StatusCode::NO_CONTENT, "20 MB (far over 64 KiB) is stored: there is no quota");
        let over = "x".repeat(MAX_BODY_BYTES);
        let (s, _, _) = send(&f.app, post_kv(kv(json!([{"seq": 2, "key": "over", "value": over}]), "c"), Some("tok"))).await;
        assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE, "a body over 32 MB is refused");
        let (rev, data) = f.local().store.snapshot().unwrap();
        assert_eq!((rev, data["big"].len(), data.contains_key("over")), (1, 20 * 1024 * 1024, false));
    }

    #[tokio::test]
    async fn events_send_a_snapshot_when_behind_then_changes() {
        let f = fixture();
        f.local().store.apply("a", Source::Tab, &[Op { seq: 1, key: "k".into(), value: Some("1".into()) }]).unwrap();
        for since in [0, 99] {
            let mut s = open_events(&f, since).await;
            let (name, data) = next_event(&mut s).await.unwrap();
            assert_eq!((name.as_str(), data), ("snapshot", json!({"rev": 1, "seq": 0, "data": {"k": "1"}})), "since={since}");
        }
        let mut s = open_events(&f, 0).await;
        next_event(&mut s).await.unwrap();
        f.local().store.apply("b", Source::Cli, &[Op { seq: 1, key: "k".into(), value: None }]).unwrap();
        let (name, data) = next_event(&mut s).await.unwrap();
        assert_eq!(name, "change");
        assert_eq!(data, json!({"rev": 2, "client": "b", "seq": 1, "source": "cli", "ops": [{"key": "k", "value": null}]}));
    }

    #[tokio::test]
    async fn the_snapshot_tells_the_last_write_of_the_client() {
        let f = fixture();
        let ops = [Op { seq: 1, key: "k".into(), value: Some("1".into()) }, Op { seq: 2, key: "k".into(), value: Some("2".into()) }];
        f.local().store.apply("me", Source::Tab, &ops).unwrap();
        let mut s = open_events_at(&f, "/__plopp/events?token=tok&since=0&client=me").await;
        let (name, data) = next_event(&mut s).await.unwrap();
        assert_eq!((name.as_str(), data), ("snapshot", json!({"rev": 1, "seq": 2, "data": {"k": "2"}})));
    }

    #[tokio::test]
    async fn events_at_the_current_revision_start_with_the_next_change() {
        let f = fixture();
        f.local().store.apply("a", Source::Tab, &[Op { seq: 1, key: "k".into(), value: Some("1".into()) }]).unwrap();
        let mut s = open_events(&f, 1).await;
        f.local().store.apply("a", Source::Tab, &[Op { seq: 2, key: "k".into(), value: Some("2".into()) }]).unwrap();
        let (name, data) = next_event(&mut s).await.unwrap();
        assert_eq!((name.as_str(), data["rev"].clone(), data["ops"][0]["value"].clone()), ("change", json!(2), json!("2")));
    }

    #[tokio::test]
    async fn event_streams_end_when_the_server_stops() {
        let f = fixture();
        let mut s = open_events(&f, 0).await;
        f.stop.send(true).unwrap();
        assert!(next_event(&mut s).await.is_none());
    }

    #[tokio::test]
    async fn files_round_trip_over_http() {
        let f = fixture();
        let (s, _, _) = send(&f.app, req("PUT", "/__plopp/files/write?path=notes%2Fa%20b.txt", Some("tok"), Body::from("hello"))).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _, list) = send(&f.app, req("GET", "/__plopp/files/list?path=notes", Some("tok"), Body::empty())).await;
        assert_eq!(s, StatusCode::OK);
        let list: serde_json::Value = serde_json::from_str(&list).unwrap();
        assert_eq!((list[0]["name"].clone(), list[0]["dir"].clone(), list[0]["size"].clone()), (json!("a b.txt"), json!(false), json!(5)));
        let (s, h, body) = send(&f.app, req("GET", "/__plopp/files/read?path=notes/a%20b.txt", Some("tok"), Body::empty())).await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "hello"));
        assert_eq!(h["content-type"], "application/octet-stream");
        assert_eq!(send(&f.app, req("GET", "/__plopp/files/list", Some("tok"), Body::empty())).await.0, StatusCode::OK, "path defaults to the area");
        assert_eq!(send(&f.app, req("POST", "/__plopp/files/remove?path=notes", Some("tok"), Body::empty())).await.0, StatusCode::NO_CONTENT);
        assert_eq!(send(&f.app, req("GET", "/__plopp/files/read?path=notes/a%20b.txt", Some("tok"), Body::empty())).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn file_errors_map_to_status_codes() {
        let f = fixture();
        for (uri, want) in [
            ("/__plopp/files/read?path=..%2F..%2Fsecret.txt", StatusCode::FORBIDDEN),
            ("/__plopp/files/read?path=%40exports%2Fa.csv", StatusCode::FORBIDDEN),
            ("/__plopp/files/read?path=missing.txt", StatusCode::NOT_FOUND),
        ] {
            assert_eq!(send(&f.app, req("GET", uri, Some("tok"), Body::empty())).await.0, want, "{uri}");
        }
        assert_eq!(send(&f.app, req("POST", "/__plopp/files/remove?path=", Some("tok"), Body::empty())).await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn pick_grants_a_declared_folder() {
        let t = tempfile::tempdir().unwrap();
        let chosen = t.path().join("Exports");
        std::fs::create_dir_all(&chosen).unwrap();
        let answer = chosen.clone();
        let f = fixture_with(Arc::new(move |d: &FolderDecl| -> Option<PathBuf> { (d.id == "exports").then(|| answer.clone()) }));
        let (s, _, body) = send(&f.app, req("POST", "/__plopp/files/pick?folder=exports", Some("tok"), Body::empty())).await;
        assert_eq!((s, serde_json::from_str::<serde_json::Value>(&body).unwrap()), (StatusCode::OK, json!({"granted": true, "name": "Exports"})));
        let w = req("PUT", "/__plopp/files/write?path=%40exports%2Fr.csv", Some("tok"), Body::from("a,b"));
        assert_eq!(send(&f.app, w).await.0, StatusCode::NO_CONTENT);
        assert_eq!(std::fs::read_to_string(chosen.join("r.csv")).unwrap(), "a,b");
        let other = req("POST", "/__plopp/files/pick?folder=photos", Some("tok"), Body::empty());
        assert_eq!(send(&f.app, other).await.0, StatusCode::NOT_FOUND, "only folders from plopp.json");
        let cancelled = fixture(); // its picker returns None
        let (_, _, body) = send(&cancelled.app, req("POST", "/__plopp/files/pick?folder=exports", Some("tok"), Body::empty())).await;
        assert_eq!(serde_json::from_str::<serde_json::Value>(&body).unwrap(), json!({"granted": false}));
    }

    /// Writes down each call and answers 418.
    #[derive(Clone, Default)]
    struct Recorder(Arc<std::sync::Mutex<Vec<String>>>);

    impl Recorder {
        fn call<'a>(&self, text: String) -> BoxFuture<'a, Response> {
            self.0.lock().unwrap().push(text);
            Box::pin(async { StatusCode::IM_A_TEAPOT.into_response() })
        }
    }

    impl CustomBackend for Recorder {
        fn page<'a>(&'a self, cfg: &'a AppConfig, uri: &'a Uri, rel: &'a str) -> BoxFuture<'a, Response> {
            self.call(format!("page {} {uri} {rel}", cfg.meta.id))
        }
        fn kv_write<'a>(&'a self, client: &'a str, ops: &'a [Op]) -> BoxFuture<'a, Response> {
            self.call(format!("kv {client} {}", ops.len()))
        }
        fn events<'a>(&'a self, since: u64, client: &'a str, _: watch::Receiver<bool>) -> BoxFuture<'a, Response> {
            self.call(format!("events {since} {client}"))
        }
        fn files<'a>(&'a self, method: Method, op: &'a str, path: &'a str, body: Bytes) -> BoxFuture<'a, Response> {
            self.call(format!("files {method} {op} {path} {}", body.len()))
        }
        fn pick<'a>(&'a self, app: &'a str, folder: FolderDecl, _: watch::Receiver<bool>) -> BoxFuture<'a, Response> {
            self.call(format!("pick {app} {}", folder.id))
        }
    }

    #[tokio::test]
    async fn a_custom_backend_gets_every_request_only_after_the_checks() {
        let t = tempfile::tempdir().unwrap();
        let seen = Recorder::default();
        let cfg = Arc::new(AppConfig { backend: Backend::Custom(Box::new(seen.clone())), ..config(t.path(), no_picker()) });
        let (_stop, rx) = watch::channel(false);
        let app = router(cfg, 4000, rx);
        let kv_body = || json!([{ "seq": 1, "key": "k", "value": "v" }]);
        // One request per route, for a token (None: no header) and a Host.
        let routes = |token: Option<&str>, host: &str| {
            let mut all = vec![
                post_kv(kv(kv_body(), "c"), token),
                req("GET", "/__plopp/events?since=7&client=c", token, Body::empty()),
                req("GET", "/__plopp/files/list?path=a", token, Body::empty()),
                req("GET", "/__plopp/files/read?path=a", token, Body::empty()),
                req("PUT", "/__plopp/files/write?path=a", token, Body::from("xyz")),
                req("POST", "/__plopp/files/remove?path=a", token, Body::empty()),
                req("POST", "/__plopp/files/pick?folder=exports", token, Body::empty()),
            ];
            for r in &mut all {
                r.headers_mut().insert("host", host.parse().unwrap());
            }
            all
        };

        // Refused before the backend: another host, no or a wrong token, a folder the manifest does not declare.
        let mut other = req("GET", "/", None, Body::empty());
        other.headers_mut().insert("host", "evil.example".parse().unwrap());
        assert_eq!(send(&app, other).await.0, StatusCode::MISDIRECTED_REQUEST);
        for token in [None, Some("wrong")] {
            for r in routes(token, HOST) {
                let uri = r.uri().to_string();
                assert_eq!(send(&app, r).await.0, StatusCode::UNAUTHORIZED, "{token:?} {uri}");
            }
        }
        for r in routes(Some("tok"), "evil.example") {
            let uri = r.uri().to_string();
            assert_eq!(send(&app, r).await.0, StatusCode::MISDIRECTED_REQUEST, "{uri}");
        }
        // The event stream can take the token in the query; a wrong one is refused there too.
        let wrong = "/__plopp/events?token=wrong&since=7&client=c";
        assert_eq!(send(&app, req("GET", wrong, None, Body::empty())).await.0, StatusCode::UNAUTHORIZED);
        let mut query = req("GET", "/__plopp/events?token=tok&since=7&client=c", None, Body::empty());
        query.headers_mut().insert("host", "evil.example".parse().unwrap());
        assert_eq!(send(&app, query).await.0, StatusCode::MISDIRECTED_REQUEST);
        assert_eq!(send(&app, req("POST", "/__plopp/files/pick?folder=nope", Some("tok"), Body::empty())).await.0, StatusCode::NOT_FOUND);
        assert!(seen.0.lock().unwrap().is_empty());

        let mut accepted = vec![req("GET", "/a%20b.html?q=1", None, Body::empty())];
        accepted.extend(routes(Some("tok"), HOST));
        for r in accepted {
            assert_eq!(send(&app, r).await.0, StatusCode::IM_A_TEAPOT);
        }
        let want = ["page com.x.todo /a%20b.html?q=1 /a b.html", "kv c 1", "events 7 c", "files GET list a 0", "files GET read a 0", "files PUT write a 3", "files POST remove a 0", "pick Todo exports"];
        assert_eq!(*seen.0.lock().unwrap(), want);
    }

    #[test]
    fn only_http_https_and_mailto_links_are_let_through() {
        assert_eq!(outside_url("https://example.com/a?b=1#c").as_deref(), Some("https://example.com/a?b=1#c"));
        assert_eq!(outside_url("HTTP://Example.com").as_deref(), Some("http://example.com/"), "the normal form is passed on");
        assert_eq!(outside_url("mailto:a@example.com?subject=Hi%20there").as_deref(), Some("mailto:a@example.com?subject=Hi%20there"));
        assert_eq!(outside_url("https://example.com/a b\n").as_deref(), Some("https://example.com/a%20b"), "nothing but a link reaches the opener");
        for no in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<p>x",
            "plopp://open/com.x.todo",
            "tel:+491234",
            "ftp://example.com/x",
            "x-apple.systempreferences:com.apple.preference.security",
            "ssh://host",
            "about:blank",
            "blob:https://example.com/1",
            "//example.com/x",
            "/etc/passwd",
            "example.com",
            "-a Calculator",
            "https://",
            "",
            " ",
        ] {
            assert_eq!(outside_url(no), None, "{no:?}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_CHARS));
        assert_eq!(outside_url(&long), None);
    }

    #[test]
    fn the_encoded_link_is_limited_too() {
        // 2000 characters, each 2 bytes in UTF-8 and 6 chars once percent-encoded: under the limit raw, over it encoded.
        let link = format!("https://example.com/{}", "\u{e4}".repeat(2000));
        assert!(link.chars().count() < MAX_URL_CHARS);
        assert_eq!(outside_url(&link), None);
    }

    #[tokio::test]
    async fn opening_a_link_needs_the_token() {
        let (f, opened) = fixture_opening();
        for token in [None, Some("wrong"), Some("tok-but-longer")] {
            assert_eq!(send(&f.app, open_req("https://example.com/", token)).await.0, StatusCode::UNAUTHORIZED);
        }
        // The token in the query is for the event stream only.
        let mut r = req("POST", "/__plopp/open?token=tok", None, Body::from(r#"{"url":"https://example.com/"}"#));
        r.headers_mut().insert("content-type", "application/json".parse().unwrap());
        assert_eq!(send(&f.app, r).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(send(&f.app, req("GET", "/__plopp/open?url=https://example.com/", Some("tok"), Body::empty())).await.0, StatusCode::METHOD_NOT_ALLOWED);
        assert!(opened.lock().unwrap().is_empty(), "nothing was opened");
    }

    #[tokio::test]
    async fn only_the_three_schemes_reach_the_opener() {
        let (f, opened) = fixture_opening();
        for url in ["https://example.com/docs", "http://example.com/", "mailto:a@example.com"] {
            assert_eq!(send(&f.app, open_req(url, Some("tok"))).await.0, StatusCode::NO_CONTENT, "{url}");
        }
        for url in ["file:///etc/passwd", "javascript:alert(1)", "plopp://x", "tel:1", "x-apple.systempreferences:x", "/relative", ""] {
            let (status, _, body) = send(&f.app, open_req(url, Some("tok"))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{url}");
            assert!(body.contains("http:, https: and mailto:"), "{body}");
        }
        // A body that is not the expected JSON is refused before anything is opened.
        let mut bad = req("POST", "/__plopp/open", Some("tok"), Body::from("https://example.com/"));
        bad.headers_mut().insert("content-type", "application/json".parse().unwrap());
        assert!(send(&f.app, bad).await.0.is_client_error());
        assert_eq!(*opened.lock().unwrap(), ["https://example.com/docs", "http://example.com/", "mailto:a@example.com"]);
    }

    #[test]
    fn link_limit_lets_ten_through_then_waits() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut limit = LinkLimit::new(MAX_LINKS, LINK_WINDOW);
        for i in 0..10 {
            assert!(limit.allow(at(i * 100)), "link {i}");
        }
        assert!(!limit.allow(at(1_000)), "the eleventh link within 10 s");
        assert!(!limit.allow(at(9_999)));
        assert!(limit.allow(at(10_000)), "10 s after the first link, one more can go");
        assert!(!limit.allow(at(10_050)), "the second link is only 9.95 s old");
        assert!(limit.allow(at(10_100)));
        // After a quiet time the app has all ten again; the refused links above did not count.
        for i in 0..10 {
            assert!(limit.allow(at(30_000 + i)), "link {i} after the quiet time");
        }
        assert!(!limit.allow(at(30_010)));
    }

    #[tokio::test]
    async fn a_flood_of_links_opens_only_ten() {
        let (f, opened) = fixture_opening();
        let mut answers = Vec::new();
        for i in 0..11 {
            answers.push(send(&f.app, open_req(&format!("https://example.com/{i}"), Some("tok"))).await.0);
        }
        assert_eq!(answers[..10], [StatusCode::NO_CONTENT; 10]);
        let (status, _, body) = send(&f.app, open_req("https://example.com/12", Some("tok"))).await;
        assert_eq!((answers[10], status), (StatusCode::TOO_MANY_REQUESTS, StatusCode::TOO_MANY_REQUESTS));
        assert!(body.contains("at most 10 links in 10 seconds"), "{body}");
        // A link with another scheme is still refused as such, also over the limit.
        assert_eq!(send(&f.app, open_req("file:///etc/passwd", Some("tok"))).await.0, StatusCode::BAD_REQUEST);
        let opened = opened.lock().unwrap();
        assert_eq!(opened.len(), 10, "{opened:?}");
        assert_eq!(opened[9], "https://example.com/9");
    }

    #[tokio::test]
    async fn file_endpoints_need_the_token() {
        let f = fixture();
        let endpoints = [
            ("GET", "/__plopp/files/list?path="),
            ("GET", "/__plopp/files/read?path=a"),
            ("PUT", "/__plopp/files/write?path=a"),
            ("POST", "/__plopp/files/remove?path=a"),
            ("POST", "/__plopp/files/pick?folder=exports"),
        ];
        for (method, uri) in endpoints {
            assert_eq!(send(&f.app, req(method, uri, None, Body::from("x"))).await.0, StatusCode::UNAUTHORIZED, "{uri}");
            assert_eq!(send(&f.app, req(method, uri, Some("nope"), Body::from("x"))).await.0, StatusCode::UNAUTHORIZED, "{uri}");
        }
        assert!(f.local().files.read("a").is_err(), "nothing was written");
    }

    #[tokio::test]
    async fn the_query_token_works_only_on_the_event_stream() {
        let f = fixture();
        let mut r = req("POST", "/__plopp/kv?token=tok", None, kv(json!([{"seq": 1, "key": "a", "value": "1"}]), "c"));
        r.headers_mut().insert("content-type", "application/json".parse().unwrap());
        assert_eq!(send(&f.app, r).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(send(&f.app, req("GET", "/__plopp/files/list?token=tok", None, Body::empty())).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(f.local().store.rev(), 0);
        let _ = open_events(&f, 0).await; // asserts 200 with ?token=
    }
}
