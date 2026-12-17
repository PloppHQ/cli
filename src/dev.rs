//! `plopp dev <bundle>`: serves the bundle with a working SDK for browser tests, without
//! Plopp. Storage and files live in a temp folder that is removed when `dev` ends.
use crate::fail::Fail;
use plopp_kit::manifest::FolderDecl;
use plopp_kit::{new_token, read_bundle, AppConfig, AppMeta, AppServer, Backend, Files, Local, Picker, Store, UrlOpener};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// `plopp.app.host` in a `dev` page.
pub const DEV_HOST: &str = "This Mac";

pub struct Dev {
    pub server: AppServer,
    pub meta: AppMeta,
    pub url: String,
    /// `kv.sqlite` and `files/` of this run.
    pub data: PathBuf,
}

/// `plopp.files.pick(id)` in `dev`: no dialog; the folder `<data>/picked/<id>` is granted.
fn picker(data: &Path) -> Picker {
    let root = data.join("picked");
    Arc::new(move |f: &FolderDecl| pick_folder(&root, &f.id))
}

/// Grants `<root>/<id>` only when `id` is exactly one normal path component, so it cannot leave `root`.
fn pick_folder(root: &Path, id: &str) -> Option<PathBuf> {
    let mut parts = Path::new(id).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(c)), None) if c == id => {}
        _ => return None,
    }
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).ok().map(|()| dir)
}

/// Opens links the page asks for (`server.rs` lets only http, https and mailto through) in the default browser.
pub fn browser() -> UrlOpener {
    Arc::new(|url: &str| {
        let _ = std::process::Command::new("/usr/bin/open").arg(url).status();
    })
}

/// Serves `bundle` with its data in `data` (an empty folder). Must run inside a tokio runtime.
pub async fn start(bundle: &Path, data: &Path, opener: UrlOpener) -> Result<Dev, Fail> {
    let meta = read_bundle(bundle).map_err(|e| Fail::new("bad_bundle", format!("{e}; run plopp validate for details")))?;
    let store = Store::open(&data.join("kv.sqlite")).map_err(|e| Fail::new("io", e.to_string()))?;
    let cfg = AppConfig {
        meta: meta.clone(),
        host: DEV_HOST.into(),
        token: new_token(),
        opener,
        backend: Backend::Local(Local {
            bundle: bundle.to_path_buf(),
            store: Arc::new(store),
            files: Arc::new(Files::new(data.join("files"), HashMap::new())),
            picker: picker(data),
        }),
    };
    let server = AppServer::start(cfg).await?;
    let url = format!("http://127.0.0.1:{}/", server.port);
    Ok(Dev { server, meta, url, data: data.to_path_buf() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::Mutex;

    /// A plain HTTP/1.1 request; answers (status, body).
    fn http(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let extra: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        write!(s, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n{body}", body.len()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        let status = out[9..12].parse().unwrap();
        (status, out.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default())
    }

    fn token(page: &str) -> String {
        let at = page.find("\"token\":\"").unwrap() + 9;
        page[at..at + 64].to_string()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dev_serves_the_page_with_the_sdk_and_keeps_data_in_the_temp_folder() {
        let t = tempfile::tempdir().unwrap();
        let b = t.path().join("Todo.plppx");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("index.html"), "<!doctype html><html><head><title>Todo</title></head><body>hi</body></html>").unwrap();
        std::fs::write(b.join("plopp.json"), r#"{"id":"com.x.todo","folders":[{"id":"exports","reason":"CSV"}]}"#).unwrap();
        let data = t.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let opened = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = opened.clone();
        let dev = start(&b, &data, Arc::new(move |u: &str| seen.lock().unwrap().push(u.into()))).await.unwrap();
        assert_eq!(dev.url, format!("http://127.0.0.1:{}/", dev.server.port));
        let port = dev.server.port;
        let (status, page, tok) = tokio::task::spawn_blocking(move || {
            let (s, p) = http(port, "GET", "/", &[], "");
            let tok = token(&p);
            (s, p, tok)
        })
        .await
        .unwrap();
        assert_eq!(status, 200);
        assert!(page.contains("window.__PLOPP__") && page.contains("\"host\":\"This Mac\""), "the SDK is in the page");
        let t2 = tok.clone();
        let (kv, pick, link) = tokio::task::spawn_blocking(move || {
            let kv = http(port, "POST", "/__plopp/kv", &[("x-plopp-token", &t2), ("content-type", "application/json")], r#"{"client":"c","source":"tab","ops":[{"seq":1,"key":"k","value":"v"}]}"#);
            let pick = http(port, "POST", "/__plopp/files/pick?folder=exports", &[("x-plopp-token", &t2)], "");
            let link = http(port, "POST", "/__plopp/open", &[("x-plopp-token", &t2), ("content-type", "application/json")], r#"{"url":"https://plopp.app"}"#);
            (kv, pick, link)
        })
        .await
        .unwrap();
        assert_eq!(kv.0, 204, "{kv:?}");
        assert!(data.join("kv.sqlite").is_file(), "storage is in the temp folder");
        assert_eq!(pick.0, 200, "{pick:?}");
        assert!(data.join("picked/exports").is_dir());
        assert_eq!(link.0 / 100, 2, "{link:?}");
        assert_eq!(*opened.lock().unwrap(), ["https://plopp.app/"]);
        dev.server.stop().await;
    }

    #[test]
    fn the_picker_grants_only_a_plain_folder_id() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("data/picked");
        let outside = t.path().join("outside");
        for id in ["../x", "../../x", "/tmp", "", "a/b", ".", "..", outside.to_str().unwrap()] {
            assert_eq!(pick_folder(&root, id), None, "{id:?} is refused");
        }
        assert!(!root.exists() && !t.path().join("data/x").exists() && !outside.exists(), "nothing was created");
        assert_eq!(pick_folder(&root, "exports"), Some(root.join("exports")));
        assert!(root.join("exports").is_dir());
    }

    #[tokio::test]
    async fn dev_refuses_a_bundle_that_cannot_be_read() {
        let t = tempfile::tempdir().unwrap();
        let b = t.path().join("Empty.plppx");
        std::fs::create_dir_all(&b).unwrap();
        let e = start(&b, t.path(), browser()).await.err().unwrap();
        assert_eq!(e.code, "bad_bundle");
        assert!(e.message.contains("index.html"));
    }
}
