use crate::site::WebsiteDecl;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const MAX_BUNDLE_BYTES: u64 = 50 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArgumentDecl {
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionDecl {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub argument: Option<ArgumentDecl>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WidgetSize {
    Small,
    Medium,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetDecl {
    pub id: String,
    pub title: String,
    pub size: WidgetSize,
    pub page: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FolderDecl {
    pub id: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppMeta {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: Option<String>,
    pub icon: Option<String>,
    pub actions: Vec<ActionDecl>,
    pub widgets: Vec<WidgetDecl>,
    pub folders: Vec<FolderDecl>,
    /// Set for a website app: Plopp shows this website, not the bundle's pages.
    pub website: Option<WebsiteDecl>,
}

#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    #[error("the bundle has no index.html")]
    NoIndex,
    #[error("the bundle is {bytes} bytes; the limit is 50 MB")]
    TooLarge { bytes: u64 },
    #[error("plopp.json is not valid: {0}")]
    BadManifest(String),
    #[error("\"{0}\" is not a valid app id (use lowercase reverse-domain form, e.g. com.example.todo)")]
    BadId(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Default, Deserialize)]
struct RawManifest {
    id: Option<String>,
    name: Option<String>,
    description: Option<String>,
    version: Option<String>,
    icon: Option<String>,
    #[serde(default)]
    actions: Vec<ActionDecl>,
    #[serde(default)]
    widgets: Vec<WidgetDecl>,
    #[serde(default)]
    folders: Vec<FolderDecl>,
    website: Option<WebsiteDecl>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HtmlMeta {
    pub title: Option<String>,
    pub description: Option<String>,
    pub icon: Option<String>,
}

/// Names that macOS tools add and that never belong to an app.
pub fn is_junk(name: &str) -> bool {
    name.starts_with("._") || name == "__MACOSX" || name == ".DS_Store"
}

pub fn valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    id.len() <= 128
        && parts.len() >= 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && !p.starts_with('-')
                && !p.ends_with('-')
                && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

pub fn slug(s: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() { "app".into() } else { out }
}

pub fn bundle_size(dir: &Path) -> std::io::Result<u64> {
    let mut total = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if is_junk(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let meta = std::fs::symlink_metadata(entry.path())?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            total += bundle_size(&entry.path())?;
        } else {
            total += meta.len();
        }
    }
    Ok(total)
}

/// All start tags `<name ...>` (exact tag name, case-insensitive), as slices of the original text.
fn tags<'a>(html: &'a str, name: &str) -> Vec<&'a str> {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{name}");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = lower[from..].find(&open) {
        let start = from + i;
        let after = lower.as_bytes().get(start + open.len()).copied();
        if matches!(after, Some(b) if b.is_ascii_whitespace() || b == b'>' || b == b'/') {
            if let Some(end) = lower[start..].find('>') {
                out.push(&html[start..start + end + 1]);
                from = start + end + 1;
                continue;
            }
        }
        from = start + open.len();
    }
    out
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let key = format!("{name}=");
    let mut from = 0;
    while let Some(i) = lower[from..].find(&key) {
        let at = from + i;
        if lower[..at].chars().last().is_some_and(|c| c.is_whitespace()) {
            let rest = &tag[at + key.len()..];
            return Some(match rest.chars().next() {
                Some(q @ ('"' | '\'')) => rest[1..].split(q).next().unwrap_or("").to_string(),
                _ => rest.split(|c: char| c.is_whitespace() || c == '>' || c == '/').next().unwrap_or("").to_string(),
            });
        }
        from = at + key.len();
    }
    None
}

fn decode(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

pub fn html_meta(html: &str) -> HtmlMeta {
    let lower = html.to_ascii_lowercase();
    let title = tags(html, "title").first().and_then(|t| {
        let start = html.find(t)? + t.len();
        let end = lower[start..].find("</title>")? + start;
        let text = decode(html[start..end].trim());
        (!text.is_empty()).then_some(text)
    });
    let description = tags(html, "meta").into_iter().find_map(|t| {
        (attr(t, "name")?.eq_ignore_ascii_case("description")).then(|| attr(t, "content")).flatten().map(|s| decode(&s))
    });
    let icon = tags(html, "link").into_iter().find_map(|t| {
        let rel = attr(t, "rel")?.to_ascii_lowercase();
        rel.split_whitespace().any(|r| r == "icon").then(|| attr(t, "href")).flatten()
    });
    HtmlMeta { title, description, icon }
}

pub fn read_bundle(dir: &Path) -> Result<AppMeta, BundleError> {
    let index = dir.join("index.html");
    if !index.is_file() {
        return Err(BundleError::NoIndex);
    }
    let bytes = bundle_size(dir)?;
    if bytes > MAX_BUNDLE_BYTES {
        return Err(BundleError::TooLarge { bytes });
    }
    let html = String::from_utf8_lossy(&std::fs::read(&index)?).into_owned();
    let hm = html_meta(&html);
    let raw: RawManifest = match std::fs::read(dir.join("plopp.json")) {
        Ok(t) => serde_json::from_slice(&t).map_err(|e| BundleError::BadManifest(e.to_string()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => RawManifest::default(),
        Err(e) => return Err(e.into()),
    };
    let stem = dir.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let id = match raw.id {
        Some(id) if valid_id(&id) => id,
        Some(id) => return Err(BundleError::BadId(id)),
        None => format!("local.{}", slug(&stem)),
    };
    if let Some(website) = &raw.website {
        website.check().map_err(BundleError::BadManifest)?;
    }
    let nonblank = |s: Option<String>| s.filter(|v| !v.trim().is_empty());
    Ok(AppMeta {
        id,
        name: nonblank(raw.name).or(hm.title).unwrap_or(stem),
        description: nonblank(raw.description).or(hm.description).unwrap_or_default(),
        version: nonblank(raw.version),
        icon: nonblank(raw.icon).or_else(|| dir.join("icon.png").is_file().then(|| "icon.png".to_string())).or(hm.icon),
        actions: raw.actions,
        widgets: raw.widgets,
        folders: raw.folders,
        website: raw.website,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn bundle(dir: &Path, name: &str, index: &str, manifest: Option<&str>) -> PathBuf {
        let b = dir.join(name);
        fs::create_dir_all(&b).unwrap();
        fs::write(b.join("index.html"), index).unwrap();
        if let Some(m) = manifest {
            fs::write(b.join("plopp.json"), m).unwrap();
        }
        b
    }

    #[test]
    fn html_meta_reads_title_description_and_icon() {
        let m = html_meta(r#"<html><head><TITLE> Todo &amp; More </TITLE>
            <meta name="description" content="Tasks for the week">
            <link rel="shortcut icon" href='fav.png'></head></html>"#);
        assert_eq!(m.title.as_deref(), Some("Todo & More"));
        assert_eq!(m.description.as_deref(), Some("Tasks for the week"));
        assert_eq!(m.icon.as_deref(), Some("fav.png"));
    }

    #[test]
    fn html_meta_ignores_header_and_similar_tags() {
        let m = html_meta(r#"<header><titlebar>x</titlebar></header><link rel="stylesheet" href="a.css">"#);
        assert_eq!(m, HtmlMeta { title: None, description: None, icon: None });
    }

    #[test]
    fn valid_ids() {
        for ok in ["com.example.todo", "local.todo", "app.plopp.my-tool", "a1.b2"] {
            assert!(valid_id(ok), "{ok}");
        }
        for bad in ["todo", "Com.Example", "com..x", "com.-x", "com.x-", "com.ex ample", ""] {
            assert!(!valid_id(bad), "{bad}");
        }
    }

    #[test]
    fn slug_makes_id_parts() {
        assert_eq!(slug("Mein Tool"), "mein-tool");
        assert_eq!(slug("  Todo!! 2 "), "todo-2");
        assert_eq!(slug("ÜÜ"), "app");
    }

    #[test]
    fn icon_png_is_used_before_the_favicon_link() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), "A.plppx", r#"<head><link rel="icon" href="f.png"></head>"#, None);
        assert_eq!(read_bundle(&b).unwrap().icon.as_deref(), Some("f.png"));
        std::fs::write(b.join("icon.png"), "x").unwrap();
        assert_eq!(read_bundle(&b).unwrap().icon.as_deref(), Some("icon.png"));
        std::fs::write(b.join("plopp.json"), r#"{"icon":"logo.svg"}"#).unwrap();
        assert_eq!(read_bundle(&b).unwrap().icon.as_deref(), Some("logo.svg"));
    }

    #[test]
    fn manifest_values_win() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), "Todo.plppx", "<title>From Title</title>", Some(r#"{
            "id": "com.example.todo", "name": "Todo", "description": "D", "version": "1.0.0", "icon": "icon.png",
            "actions": [{ "id": "add", "title": "Add Task…", "argument": { "label": "Task" } }],
            "widgets": [{ "id": "open", "title": "Open tasks", "size": "medium", "page": "widgets/open.html" }],
            "folders": [{ "id": "exports", "reason": "Save CSV" }] }"#));
        let m = read_bundle(&b).unwrap();
        assert_eq!(m.id, "com.example.todo");
        assert_eq!(m.name, "Todo");
        assert_eq!(m.description, "D");
        assert_eq!(m.version.as_deref(), Some("1.0.0"));
        assert_eq!(m.icon.as_deref(), Some("icon.png"));
        assert_eq!(m.actions[0].argument.as_ref().unwrap().label, "Task");
        assert_eq!(m.widgets[0].size, WidgetSize::Medium);
        assert_eq!(m.folders[0].id, "exports");
    }

    #[test]
    fn a_website_is_read_and_checked() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), "Linear.plppx", "x", Some(r#"{"website": {"url": "https://linear.app/", "domains": ["linear.app"]}}"#));
        assert_eq!(read_bundle(&b).unwrap().website, Some(WebsiteDecl { url: "https://linear.app/".into(), domains: vec!["linear.app".into()] }));
        let bad = bundle(t.path(), "Bad.plppx", "x", Some(r#"{"website": {"url": "file:///etc/passwd"}}"#));
        assert!(matches!(read_bundle(&bad), Err(BundleError::BadManifest(m)) if m.contains("website url")));
    }

    #[test]
    fn fallbacks_without_manifest() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), "Mein Tool.plppx", r#"<head><title>Notes</title><meta name="description" content="Short"><link rel="icon" href="f.png"></head>"#, None);
        let m = read_bundle(&b).unwrap();
        assert_eq!(m.id, "local.mein-tool");
        assert_eq!(m.name, "Notes");
        assert_eq!(m.description, "Short");
        assert_eq!(m.icon.as_deref(), Some("f.png"));
        assert_eq!(m.version, None);
        assert_eq!(m.website, None);
    }

    #[test]
    fn name_falls_back_to_folder_name() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), "Counter.plppx", "<p>no title</p>", Some(r#"{"name": "  "}"#));
        assert_eq!(read_bundle(&b).unwrap().name, "Counter");
    }

    #[test]
    fn errors() {
        let t = tempfile::tempdir().unwrap();
        let no_index = t.path().join("Empty.plppx");
        fs::create_dir_all(&no_index).unwrap();
        assert!(matches!(read_bundle(&no_index), Err(BundleError::NoIndex)));
        let bad_json = bundle(t.path(), "A.plppx", "x", Some("{ nope"));
        assert!(matches!(read_bundle(&bad_json), Err(BundleError::BadManifest(_))));
        let bad_id = bundle(t.path(), "B.plppx", "x", Some(r#"{"id": "Todo"}"#));
        assert!(matches!(read_bundle(&bad_id), Err(BundleError::BadId(id)) if id == "Todo"));
        let bad_size = bundle(t.path(), "C.plppx", "x", Some(r#"{"widgets":[{"id":"w","title":"W","size":"large","page":"w.html"}]}"#));
        assert!(matches!(read_bundle(&bad_size), Err(BundleError::BadManifest(_))));
    }

    #[test]
    fn too_large_bundles_are_refused() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), "Big.plppx", "x", None);
        let f = fs::File::create(b.join("big.bin")).unwrap();
        f.set_len(MAX_BUNDLE_BYTES + 1).unwrap();
        assert!(matches!(read_bundle(&b), Err(BundleError::TooLarge { .. })));
    }

    #[test]
    fn size_skips_symlinks_and_junk() {
        let t = tempfile::tempdir().unwrap();
        let b = bundle(t.path(), "S.plppx", "12345", None);
        fs::write(b.join("._index.html"), vec![0u8; 1000]).unwrap();
        fs::create_dir_all(b.join("__MACOSX")).unwrap();
        fs::write(b.join("__MACOSX").join("x"), vec![0u8; 1000]).unwrap();
        let outside = t.path().join("outside.bin");
        fs::write(&outside, vec![0u8; 5000]).unwrap();
        std::os::unix::fs::symlink(&outside, b.join("link.bin")).unwrap();
        assert_eq!(bundle_size(&b).unwrap(), 5);
    }
}
