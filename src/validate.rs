//! `plopp validate <bundle>`: structure, manifest, size, links, SDK use. Reads only.
use plopp_kit::import::{classify, Kind};
use plopp_kit::manifest::is_junk;
use plopp_kit::{read_bundle, AppMeta, BundleError};
use serde_json::{json, Value};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// The keys of `plopp.json`. Any other key is a warning: most often a typo.
const KEYS: [&str; 10] = ["$schema", "id", "name", "description", "version", "icon", "actions", "widgets", "folders", "website"];

#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub code: &'static str,
    /// The bundle file the finding is about, relative to the bundle.
    pub file: Option<String>,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct Report {
    pub app: Option<AppMeta>,
    pub errors: Vec<Finding>,
    pub warnings: Vec<Finding>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
    fn error(&mut self, code: &'static str, file: Option<&str>, message: String) {
        self.errors.push(Finding { code, file: file.map(str::to_string), message });
    }
    fn warn(&mut self, code: &'static str, file: Option<&str>, message: String) {
        self.warnings.push(Finding { code, file: file.map(str::to_string), message });
    }
    /// `{"ok","app","errors","warnings"}` for `--json`.
    pub fn to_json(&self) -> Value {
        let list = |l: &[Finding]| l.iter().map(|f| json!({ "code": f.code, "file": f.file, "message": f.message })).collect::<Vec<_>>();
        json!({
            "ok": self.ok(),
            "app": self.app.as_ref().map(|m| json!({ "id": m.id, "name": m.name, "version": m.version })),
            "errors": list(&self.errors),
            "warnings": list(&self.warnings),
        })
    }
}

pub fn validate(bundle: &Path) -> Report {
    let mut r = Report::default();
    if classify(bundle) != Some(Kind::Bundle) {
        let what = if bundle.exists() { "is not a folder whose name ends in .plppx" } else { "does not exist" };
        r.error("not_a_bundle", None, format!("{} {what}", bundle.display()));
        return r;
    }
    let meta = match read_bundle(bundle) {
        Ok(meta) => meta,
        Err(e) => {
            let (code, file) = match &e {
                BundleError::NoIndex => ("no_index", Some("index.html")),
                BundleError::TooLarge { .. } => ("too_large", None),
                BundleError::BadManifest(_) => ("bad_manifest", Some("plopp.json")),
                BundleError::BadId(_) => ("bad_id", Some("plopp.json")),
                BundleError::Io(_) => ("io", None),
            };
            r.error(code, file, e.to_string());
            return r;
        }
    };
    manifest_keys(bundle, &mut r);
    if let Some(icon) = meta.icon.as_deref().filter(|i| local(i)) {
        if !bundle.join(icon).is_file() {
            r.error("missing_file", Some("plopp.json"), format!("the icon {icon} is not in the bundle"));
        }
    }
    for w in &meta.widgets {
        if !bundle.join(&w.page).is_file() {
            r.error("missing_file", Some("plopp.json"), format!("the page {} of the widget \"{}\" is not in the bundle", w.page, w.id));
        }
    }
    let files = bundle_files(bundle);
    for rel in &files {
        let lower = rel.to_ascii_lowercase();
        let Ok(text) = fs::read_to_string(bundle.join(rel)) else { continue };
        if lower.ends_with(".html") || lower.ends_with(".htm") {
            links(bundle, rel, &text, &mut r);
        }
        if lower.ends_with(".html") || lower.ends_with(".htm") || lower.ends_with(".js") || lower.ends_with(".mjs") {
            for id in picked_folders(&text) {
                if !meta.folders.iter().any(|f| f.id == id) {
                    r.error("undeclared_folder", Some(rel), format!("plopp.files.pick(\"{id}\") asks for a folder that plopp.json does not declare in \"folders\""));
                }
            }
        }
    }
    let index = fs::read_to_string(bundle.join("index.html")).unwrap_or_default();
    // The pages of a website app are only for a Plopp that cannot show websites: they use no SDK.
    if meta.website.is_none() && !index.contains("window.plopp") {
        r.warn("no_guard", Some("index.html"), "index.html has no guard for a browser without Plopp (if (!window.plopp) …); see the template of plopp new".into());
    }
    r.app = Some(meta);
    r
}

/// Unknown keys and a missing `id` in `plopp.json`.
fn manifest_keys(bundle: &Path, r: &mut Report) {
    let raw = fs::read(bundle.join("plopp.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let Some(Value::Object(map)) = raw else {
        r.warn("no_id", None, "the bundle has no plopp.json with an id; the app's data is lost when the folder is renamed".into());
        return;
    };
    for key in map.keys().filter(|k| !KEYS.contains(&k.as_str())) {
        r.warn("unknown_key", Some("plopp.json"), format!("plopp.json has the unknown key \"{key}\""));
    }
    if !map.contains_key("id") {
        r.warn("no_id", Some("plopp.json"), "plopp.json has no id; the app's data is lost when the folder is renamed".into());
    }
}

/// A path inside the bundle (not a website, a data: URL, an anchor or a path from the server root).
fn local(link: &str) -> bool {
    !link.is_empty() && !link.contains(':') && !link.starts_with('/') && !link.starts_with('#')
}

/// The files of the bundle, relative, without Mac junk, `.git/` and symlinks.
fn bundle_files(bundle: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        let Ok(entries) = fs::read_dir(bundle.join(&rel)) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if is_junk(&name) || name == ".git" {
                continue;
            }
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                todo.push(rel.join(&name));
            } else if t.is_file() {
                out.push(rel.join(&name).to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

/// The `src=` and `href=` values of an HTML text (attribute values; text in scripts can match too).
fn attr_values(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    for key in ["src=", "href="] {
        let mut from = 0;
        while let Some(i) = lower[from..].find(key) {
            let at = from + i;
            from = at + key.len();
            if !lower[..at].ends_with(|c: char| c.is_ascii_whitespace()) {
                continue;
            }
            let rest = &html[from..];
            let value = match rest.chars().next() {
                Some(q @ ('"' | '\'')) => rest[1..].split(q).next().unwrap_or(""),
                _ => rest.split(|c: char| c.is_ascii_whitespace() || c == '>').next().unwrap_or(""),
            };
            out.push(value.to_string());
        }
    }
    out
}

/// `html` without the text between `<script ...>` and `</script` (an unclosed one runs to the end).
/// The opening tags stay, so their `src` is still checked.
fn without_script_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut from = 0;
    while let Some(i) = lower[from..].find("<script") {
        let tag = from + i;
        let after = tag + "<script".len();
        if !lower[after..].starts_with(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/') {
            out.push_str(&html[from..after]);
            from = after;
            continue;
        }
        let Some(gt) = lower[after..].find('>') else { break };
        let body = after + gt + 1;
        out.push_str(&html[from..body]);
        from = lower[body..].find("</script").map_or(html.len(), |j| body + j);
    }
    out.push_str(&html[from..]);
    out
}

/// Relative links of `page` that name no file in the bundle, or that leave it.
fn links(bundle: &Path, page: &str, html: &str, r: &mut Report) {
    let base = Path::new(page).parent().unwrap_or(Path::new(""));
    let mut seen = Vec::new();
    for value in attr_values(&without_script_text(html)) {
        let path = value.split(['?', '#']).next().unwrap_or("");
        if !local(path) || path.contains("${") || path.contains("{{") || seen.contains(&path.to_string()) {
            continue; // not a file of the bundle, or a template in a script
        }
        seen.push(path.to_string());
        let Ok(decoded) = percent_encoding::percent_decode_str(path).decode_utf8() else { continue };
        let mut at: Vec<String> = base.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        let mut outside = false;
        for c in Path::new(decoded.as_ref()).components() {
            match c {
                Component::Normal(s) => at.push(s.to_string_lossy().into_owned()),
                Component::ParentDir => outside |= at.pop().is_none(),
                _ => {}
            }
        }
        if outside {
            r.error("outside_link", Some(page), format!("{path} points outside the bundle; Plopp serves only the bundle's own files"));
            continue;
        }
        let target = bundle.join(at.join("/"));
        let ok = target.is_file() || (target.is_dir() && target.join("index.html").is_file());
        if !ok {
            r.error("missing_file", Some(page), format!("{path} is not in the bundle"));
        }
    }
}

/// The folder ids in `plopp.files.pick("…")` calls with a fixed text.
fn picked_folders(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find("files.pick(") {
        from += i + "files.pick(".len();
        let rest = text[from..].trim_start();
        let Some(q @ ('"' | '\'' | '`')) = rest.chars().next() else { continue };
        if let Some(id) = rest[1..].split(q).next() {
            if !id.contains("${") && !out.iter().any(|o| o == id) {
                out.push(id.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(dir: &Path, files: &[(&str, &str)]) -> PathBuf {
        let b = dir.join("App.plppx");
        for (name, text) in files {
            let p = b.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        b
    }

    const GUARDED: &str = "<title>App</title><script>if (!window.plopp) {}</script>";

    fn codes(l: &[Finding]) -> Vec<&str> {
        l.iter().map(|f| f.code).collect()
    }

    #[test]
    fn a_good_bundle_has_no_findings() {
        let t = tempfile::tempdir().unwrap();
        let page = format!(r##"{GUARDED}<link rel="stylesheet" href="css/app.css"><script src="./app.js?v=2"></script><a href="more/">More</a><a href="https://plopp.app">x</a><a href="#top">top</a><img src="data:image/png;base64,AA">"##);
        let b = bundle(t.path(), &[("index.html", &page), ("css/app.css", ""), ("app.js", "plopp.files.pick('exports')"), ("more/index.html", r#"<a href="../index.html">back</a>"#), ("plopp.json", r#"{"id":"com.x.app","folders":[{"id":"exports","reason":"CSV"}]}"#)]);
        let r = validate(&b);
        assert!(r.ok() && r.warnings.is_empty(), "{:?} {:?}", r.errors, r.warnings);
        assert_eq!(r.to_json()["app"], json!({"id": "com.x.app", "name": "App", "version": null}));
    }

    #[test]
    fn a_missing_index_and_a_bad_manifest_stop_the_check() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), &[("app.js", "")]);
        assert_eq!(codes(&validate(&b).errors), ["no_index"]);
        fs::write(b.join("index.html"), GUARDED).unwrap();
        fs::write(b.join("plopp.json"), "{ not json").unwrap();
        assert_eq!(codes(&validate(&b).errors), ["bad_manifest"]);
        fs::write(b.join("plopp.json"), r#"{"id":"Not An Id"}"#).unwrap();
        assert_eq!(codes(&validate(&b).errors), ["bad_id"]);
        assert!(validate(&b).app.is_none());
    }

    #[test]
    fn what_is_not_a_bundle_is_said_so() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("page.html"), GUARDED).unwrap();
        fs::create_dir_all(t.path().join("site")).unwrap();
        for p in ["page.html", "site", "missing.plppx"] {
            assert_eq!(codes(&validate(&t.path().join(p)).errors), ["not_a_bundle"], "{p}");
        }
    }

    #[test]
    fn missing_and_outside_links_are_errors_with_the_page() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), &[("index.html", &format!(r#"{GUARDED}<script src="app.js"></script><a href="../secret.txt">x</a><img src="img/a%20b.png">"#)), ("img/a b.png", ""), ("plopp.json", r#"{"id":"com.x.app"}"#)]);
        let r = validate(&b);
        assert_eq!(codes(&r.errors), ["missing_file", "outside_link"], "{:?}", r.errors);
        assert!(r.errors.iter().all(|f| f.file.as_deref() == Some("index.html")));
        assert!(r.errors[0].message.contains("app.js"));
    }

    #[test]
    fn manifest_references_and_sdk_use_are_checked() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), &[("index.html", &format!(r#"{GUARDED}<script>plopp.files.pick("photos")</script>"#)), ("plopp.json", r#"{"id":"com.x.app","icon":"icon.png","widgets":[{"id":"w","title":"W","size":"small","page":"widgets/w.html"}],"actoins":[]}"#)]);
        let r = validate(&b);
        assert_eq!(codes(&r.errors), ["missing_file", "missing_file", "undeclared_folder"], "{:?}", r.errors);
        assert_eq!(codes(&r.warnings), ["unknown_key"]);
        assert!(r.warnings[0].message.contains("actoins"));
    }

    #[test]
    fn script_text_is_not_scanned_for_links_but_script_tags_are() {
        let t = tempfile::tempdir().unwrap();
        let page = format!(r#"{GUARDED}<script>el.innerHTML = '<a href="' + url + '">x</a>'</script><SCRIPT src="missing.js"></SCRIPT>"#);
        let b = bundle(t.path(), &[("index.html", &page), ("plopp.json", r#"{"id":"com.x.app"}"#)]);
        let r = validate(&b);
        assert_eq!(codes(&r.errors), ["missing_file"], "{:?}", r.errors);
        assert!(r.errors[0].message.contains("missing.js"));
    }

    #[test]
    fn a_website_app_needs_no_guard_and_a_bad_address_is_an_error() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), &[("index.html", "<title>Linear</title>"), ("plopp.json", r#"{"id":"web.linear-app","website":{"url":"https://linear.app/","domains":["linear.app"]}}"#)]);
        let r = validate(&b);
        assert!(r.ok() && r.warnings.is_empty(), "{r:?}");
        let b = bundle(t.path(), &[("plopp.json", r#"{"id":"web.linear-app","website":{"url":"https://linear.app/","domains":["*.linear.app"]}}"#)]);
        assert_eq!(codes(&validate(&b).errors), ["bad_manifest"]);
    }

    #[test]
    fn warnings_do_not_fail_the_bundle() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), &[("index.html", "<title>No guard</title>")]);
        let r = validate(&b);
        assert!(r.ok());
        assert_eq!(codes(&r.warnings), ["no_id", "no_guard"]);
    }

    #[test]
    fn mac_junk_git_and_symlinks_are_not_checked() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), &[("index.html", GUARDED), ("plopp.json", r#"{"id":"com.x.app"}"#), ("._index.html", "<a href=\"gone.html\">"), (".git/x.html", "<a href=\"gone.html\">")]);
        std::os::unix::fs::symlink("/etc", b.join("etc")).unwrap();
        assert!(validate(&b).ok(), "{:?}", validate(&b).errors);
    }
}
