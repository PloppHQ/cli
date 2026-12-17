//! Import of HTML files and artifacts: an item that is not a bundle becomes a new
//! `.plppx` bundle. `inspect` only reads the item and says what would be imported; `build` copies the
//! files into a bundle in a staging folder. The program that uses this module adds that bundle to its
//! library. The app's wizard and `plopp add` use the same two functions.
use crate::manifest::{html_meta, is_junk, slug, MAX_BUNDLE_BYTES};
use crate::text::{plain_line, MAX_DESCRIPTION_CHARS, MAX_NAME_CHARS};
use serde::Serialize;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Longest page whose `<title>` and description the wizard reads.
const MAX_PAGE_BYTES: u64 = 4 * 1024 * 1024;

/// What an item the user chose or dropped is.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A `.plppx` folder, or a zip that holds one: added without a wizard.
    Bundle,
    Html,
    Folder,
    Zip,
}

/// What the Found step shows.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Found {
    pub kind: Kind,
    /// The item's name, e.g. `tool.html`.
    pub item: String,
    /// The page that becomes `index.html`, as a path in the item; `None` when the item cannot be imported.
    pub start_page: Option<String>,
    pub files: usize,
    pub bytes: u64,
    pub max_bytes: u64,
    /// Files that a page never loads and that are not copied: `.DS_Store`, `._*`, `__MACOSX/`, `.git/`, links.
    pub skipped: usize,
    /// `.env` files that are copied (they may hold secrets).
    pub env_files: Vec<String>,
    /// One HTML file only: the files next to it that it links to; they are not copied.
    pub linked: Vec<String>,
    /// One HTML file that links to files next to it: the folder the user can import instead.
    pub folder_instead: Option<String>,
    /// Defaults of the Details step.
    pub name: String,
    pub description: String,
    /// Why the item cannot be imported; the wizard then offers only Cancel.
    pub problem: Option<String>,
}

/// The new bundle's folder in the library and the app's id.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Names {
    pub folder: String,
    pub id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("zip: {0}")]
    Zip(String),
}

/// Files of a folder or zip that a page never loads. Checked for each part of a path.
pub fn skipped_name(name: &str) -> bool {
    is_junk(name) || name == ".git"
}

fn is_html(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"))
}

fn is_zip(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

/// The kind of item, or `None` when Plopp cannot add it (a picture, a folder that does not exist, …).
pub fn classify(path: &Path) -> Option<Kind> {
    if path.is_dir() {
        return Some(if path.extension().is_some_and(|e| e == "plppx") { Kind::Bundle } else { Kind::Folder });
    }
    if !path.is_file() {
        return None;
    }
    if is_html(path) {
        return Some(Kind::Html);
    }
    if !is_zip(path) {
        return None;
    }
    // A zip with a `.plppx` folder at the top or one level down is a bundle.
    let names = zip_names(path).ok()?;
    let bundle = names.iter().any(|n| Path::new(n).components().take(2).any(|c| c.as_os_str().to_string_lossy().ends_with(".plppx")));
    Some(if bundle { Kind::Bundle } else { Kind::Zip })
}

fn zip_names(path: &Path) -> Result<Vec<String>, ImportError> {
    let archive = zip::ZipArchive::new(fs::File::open(path)?).map_err(|e| ImportError::Zip(e.to_string()))?;
    Ok(archive.file_names().map(str::to_string).collect())
}

/// The files of an item that are copied, as paths in the item with their sizes, and the number skipped.
#[derive(Debug, Default, PartialEq)]
struct Listing {
    files: Vec<(PathBuf, u64)>,
    skipped: usize,
}

fn list_folder(root: &Path, rel: &Path, out: &mut Listing) -> std::io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(root.join(rel))?.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let path = rel.join(&name);
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.file_type().is_symlink() {
            out.skipped += 1; // a link may point out of the folder: never followed (as for bundles)
        } else if skipped_name(&name.to_string_lossy()) {
            out.skipped += if meta.is_dir() { count_files(&entry.path()) } else { 1 };
        } else if meta.is_dir() {
            list_folder(root, &path, out)?;
        } else {
            out.files.push((path, meta.len()));
        }
    }
    Ok(())
}

fn count_files(dir: &Path) -> usize {
    fs::read_dir(dir).map(|it| it.filter_map(Result::ok).map(|e| if e.path().is_dir() && !e.path().is_symlink() { count_files(&e.path()) } else { 1 }).sum()).unwrap_or(1).max(1)
}

/// The path a zip entry is copied to, or `None` when it is not copied: `enclosed_name` lets `..` parts
/// through when they stay inside the archive, so a path with a `..` part is refused, as are junk parts.
/// `.` parts are dropped (some zip tools write every entry as `./index.html`).
fn zip_rel(entry: &zip::read::ZipFile<'_>) -> Option<PathBuf> {
    let rel = entry.enclosed_name()?;
    let mut out = PathBuf::new();
    for c in rel.components() {
        match c {
            Component::CurDir => {}
            Component::Normal(n) if !skipped_name(&n.to_string_lossy()) => out.push(n),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

fn list_zip(path: &Path) -> Result<Listing, ImportError> {
    let mut archive = zip::ZipArchive::new(fs::File::open(path)?).map_err(|e| ImportError::Zip(e.to_string()))?;
    let mut out = Listing::default();
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|e| ImportError::Zip(e.to_string()))?;
        if entry.is_dir() {
            continue;
        }
        if entry.is_symlink() {
            out.skipped += 1; // a link is never copied (as for bundles)
            continue;
        }
        match zip_rel(&entry) {
            Some(rel) => out.files.push((rel, entry.size())),
            None => out.skipped += 1, // junk, or a path that leaves the zip or has a `..` part
        }
    }
    out.files.sort();
    Ok(out)
}

/// The one wrapping folder all files are in (a zip of a folder, e.g. `Tool.zip` with `Tool/index.html`);
/// empty when there is none. At most one folder is removed.
fn wrapper(files: &[(PathBuf, u64)]) -> PathBuf {
    let first = files.first().and_then(|(p, _)| p.components().next()).map(|c| PathBuf::from(c.as_os_str()));
    match first {
        // Every file must be inside the folder, and none may be the folder itself.
        Some(dir) if files.iter().all(|(p, _)| p.starts_with(&dir) && p != &dir) => dir,
        _ => PathBuf::new(),
    }
}

/// The start page in the top folder: `index.html`, else the only HTML file there.
fn start_page(files: &[(PathBuf, u64)], top: &Path) -> Result<PathBuf, String> {
    let pages: Vec<&PathBuf> = files.iter().map(|(p, _)| p).filter(|p| p.parent() == Some(top) && is_html(p)).collect();
    if let Some(index) = pages.iter().find(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("index.html"))) {
        return Ok((*index).clone());
    }
    match pages.len() {
        1 => Ok(pages[0].clone()),
        0 => Err("There is no HTML file at the top of the item, so there is no page to start the app.".into()),
        n => Err(format!("There are {n} HTML files and no index.html, so Plopp does not know which page starts the app.")),
    }
}

fn is_env(path: &Path) -> bool {
    path.file_name().is_some_and(|n| {
        let n = n.to_string_lossy();
        n == ".env" || n.starts_with(".env.")
    })
}

/// The files next to an HTML file that it loads or links to by a relative path (`src=`, `href=`), by name.
pub fn linked_files(html: &str, dir: &Path) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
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
            let path = value.split(['?', '#']).next().unwrap_or("");
            if path.is_empty() || path.contains(':') || path.starts_with('/') {
                continue; // a website, a data: URL, an anchor, or a path from the root of a server
            }
            let Ok(decoded) = percent_encoding::percent_decode_str(path).decode_utf8() else { continue };
            let rel = Path::new(decoded.as_ref());
            if !rel.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)) {
                continue;
            }
            let clean: PathBuf = rel.components().filter(|c| matches!(c, Component::Normal(_))).collect();
            let shown = clean.to_string_lossy().into_owned();
            if dir.join(&clean).is_file() && !out.contains(&shown) {
                out.push(shown);
            }
        }
    }
    out.sort();
    out
}

fn stem(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match name.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() && !path.is_dir() => s.to_string(),
        _ => name,
    }
}

/// The bundle folder and the id for an app name: `Todo List` gives
/// `Todo List.plppx` and `local.todo-list` (the id a bundle without `plopp.json` gets).
pub fn names(name: &str) -> Names {
    let line = plain_line(name, MAX_NAME_CHARS).replace(['/', ':'], "-");
    let base = line.trim_start_matches('.').trim();
    let base = if base.is_empty() { "App" } else { base };
    Names { folder: format!("{base}.plppx"), id: format!("local.{}", slug(base)) }
}

/// Everything Plopp needs to know about an item before the wizard starts. Reads only.
pub fn inspect(path: &Path) -> Result<Found, ImportError> {
    let kind = classify(path).ok_or_else(|| ImportError::Refused("Plopp can import an HTML file, or a folder or zip of web files.".into()))?;
    let item = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut found = Found {
        kind,
        item,
        start_page: None,
        files: 0,
        bytes: 0,
        max_bytes: MAX_BUNDLE_BYTES,
        skipped: 0,
        env_files: Vec::new(),
        linked: Vec::new(),
        folder_instead: None,
        name: plain_line(&stem(path), MAX_NAME_CHARS),
        description: String::new(),
        problem: None,
    };
    let (listing, top) = match kind {
        Kind::Bundle => return Err(ImportError::Refused("This is a Plopp app; it is added without the import wizard.".into())),
        Kind::Html => {
            let size = fs::metadata(path)?.len();
            let name = PathBuf::from(&found.item);
            (Listing { files: vec![(name, size)], skipped: 0 }, PathBuf::new())
        }
        Kind::Folder => {
            let mut l = Listing::default();
            list_folder(path, Path::new(""), &mut l)?;
            let top = wrapper(&l.files);
            (l, top)
        }
        Kind::Zip => {
            let l = list_zip(path)?;
            let top = wrapper(&l.files);
            (l, top)
        }
    };
    found.files = listing.files.len();
    found.bytes = listing.files.iter().map(|(_, s)| s).sum();
    found.skipped = listing.skipped;
    found.env_files = listing.files.iter().filter(|(p, _)| is_env(p)).map(|(p, _)| p.to_string_lossy().into_owned()).collect();
    let page = match start_page(&listing.files, &top) {
        Ok(page) => page,
        Err(why) => {
            found.problem = Some(why);
            return Ok(found);
        }
    };
    found.start_page = Some(page.to_string_lossy().into_owned());
    let html = read_page(path, kind, &page)?;
    let meta = html_meta(&html);
    // The defaults are the plain lines the bundle gets, so the wizard and `plopp add` show what is written.
    if let Some(title) = meta.title.map(|t| plain_line(&t, MAX_NAME_CHARS)).filter(|t| !t.is_empty()) {
        found.name = title;
    }
    found.description = plain_line(&meta.description.unwrap_or_default(), MAX_DESCRIPTION_CHARS);
    if kind == Kind::Html {
        let dir = path.parent().unwrap_or(Path::new("/"));
        found.linked = linked_files(&html, dir);
        if !found.linked.is_empty() {
            found.folder_instead = Some(dir.display().to_string());
        }
    }
    if found.bytes > MAX_BUNDLE_BYTES {
        found.problem = Some(format!("The item is {} MB; an app can be at most 50 MB.", found.bytes.div_ceil(1024 * 1024)));
    }
    Ok(found)
}

fn read_page(item: &Path, kind: Kind, page: &Path) -> Result<String, ImportError> {
    let mut bytes = Vec::new();
    match kind {
        Kind::Html => {
            fs::File::open(item)?.take(MAX_PAGE_BYTES).read_to_end(&mut bytes)?;
        }
        Kind::Folder => {
            fs::File::open(item.join(page))?.take(MAX_PAGE_BYTES).read_to_end(&mut bytes)?;
        }
        Kind::Zip => {
            let mut archive = zip::ZipArchive::new(fs::File::open(item)?).map_err(|e| ImportError::Zip(e.to_string()))?;
            let name = (0..archive.len())
                .find(|i| archive.by_index(*i).ok().filter(|e| !e.is_dir() && !e.is_symlink()).and_then(|e| zip_rel(&e)).as_deref() == Some(page))
                .ok_or_else(|| ImportError::Zip("the start page is missing".into()))?;
            archive.by_index(name).map_err(|e| ImportError::Zip(e.to_string()))?.take(MAX_PAGE_BYTES).read_to_end(&mut bytes)?;
        }
        Kind::Bundle => {}
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The name and description from the Details step; they go into the new bundle's `plopp.json`.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct Details {
    pub name: String,
    pub description: String,
}

/// Builds the bundle `<staging>/<folder>` from the item: copies the files that are not skipped, makes
/// the start page `index.html` and writes `plopp.json` with id, name and description. Returns its path.
pub fn build(path: &Path, details: &Details, staging: &Path) -> Result<PathBuf, ImportError> {
    let found = inspect(path)?;
    if let Some(why) = found.problem {
        return Err(ImportError::Refused(why));
    }
    let page = PathBuf::from(found.start_page.expect("an item without a problem has a start page"));
    let name = plain_line(&details.name, MAX_NAME_CHARS);
    let name = if name.is_empty() { plain_line(&found.name, MAX_NAME_CHARS) } else { name };
    let n = names(&name);
    let bundle = staging.join(&n.folder);
    fs::create_dir_all(&bundle)?;
    let top = page.parent().map(Path::to_path_buf).unwrap_or_default();
    let target = |rel: &Path| -> Option<PathBuf> {
        let inner = rel.strip_prefix(&top).ok()?;
        Some(bundle.join(if rel == page { Path::new("index.html") } else { inner }))
    };
    let mut total = 0u64;
    let mut write = |rel: &Path, reader: &mut dyn Read| -> Result<(), ImportError> {
        let Some(out) = target(rel) else { return Ok(()) };
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        // Count what is written: a file may grow after `inspect`, and a zip header can lie.
        let left = MAX_BUNDLE_BYTES.saturating_sub(total);
        total += std::io::copy(&mut reader.take(left + 1), &mut fs::File::create(&out)?)?;
        if total > MAX_BUNDLE_BYTES {
            return Err(ImportError::Refused("The item is larger than 50 MB; an app can be at most 50 MB.".into()));
        }
        Ok(())
    };
    match found.kind {
        Kind::Html => write(&page, &mut fs::File::open(path)?)?,
        Kind::Folder => {
            let mut l = Listing::default();
            list_folder(path, Path::new(""), &mut l)?;
            for (rel, _) in &l.files {
                write(rel, &mut fs::File::open(path.join(rel))?)?;
            }
        }
        Kind::Zip => {
            let mut archive = zip::ZipArchive::new(fs::File::open(path)?).map_err(|e| ImportError::Zip(e.to_string()))?;
            for i in 0..archive.len() {
                let mut entry = archive.by_index(i).map_err(|e| ImportError::Zip(e.to_string()))?;
                let Some(rel) = zip_rel(&entry) else { continue };
                if entry.is_dir() || entry.is_symlink() {
                    continue;
                }
                write(&rel, &mut entry)?;
            }
        }
        Kind::Bundle => unreachable!("inspect refuses bundles"),
    }
    let description = plain_line(&details.description, MAX_DESCRIPTION_CHARS);
    let mut manifest = serde_json::json!({ "id": n.id, "name": name });
    if !description.is_empty() {
        manifest["description"] = description.into();
    }
    // An item may bring its own plopp.json (an artifact made for Plopp): the wizard's values replace it.
    fs::write(bundle.join("plopp.json"), serde_json::to_vec_pretty(&manifest).unwrap())?;
    Ok(bundle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    pub(crate) fn zip_at(path: &Path, entries: &[(&str, &str)]) {
        use std::io::Write;
        let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (name, body) in entries {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn items_are_classified_by_what_they_are() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "Todo.plppx/index.html", "x");
        write(t.path(), "site/index.html", "x");
        write(t.path(), "tool.HTML", "x");
        write(t.path(), "photo.png", "x");
        zip_at(&t.path().join("Todo.plppx.zip"), &[("Todo.plppx/index.html", "x")]);
        zip_at(&t.path().join("wrapped.zip"), &[("out/Todo.plppx/index.html", "x")]);
        zip_at(&t.path().join("site.zip"), &[("site/index.html", "x")]);
        fs::write(t.path().join("broken.zip"), "not a zip").unwrap();
        let k = |n: &str| classify(&t.path().join(n));
        assert_eq!(k("Todo.plppx"), Some(Kind::Bundle));
        assert_eq!(k("site"), Some(Kind::Folder));
        assert_eq!(k("tool.HTML"), Some(Kind::Html));
        assert_eq!(k("Todo.plppx.zip"), Some(Kind::Bundle));
        assert_eq!(k("wrapped.zip"), Some(Kind::Bundle));
        assert_eq!(k("site.zip"), Some(Kind::Zip));
        for no in ["photo.png", "broken.zip", "missing"] {
            assert_eq!(k(no), None, "{no}");
        }
    }

    #[test]
    fn one_html_file_gives_its_title_and_description() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "tool.html", r#"<title>Unit Converter</title><meta name="description" content="Converts units">"#);
        let f = inspect(&t.path().join("tool.html")).unwrap();
        assert_eq!((f.kind, f.item.as_str(), f.start_page.as_deref(), f.files), (Kind::Html, "tool.html", Some("tool.html"), 1));
        assert_eq!((f.name.as_str(), f.description.as_str(), f.problem.clone()), ("Unit Converter", "Converts units", None));
        assert!(f.linked.is_empty() && f.folder_instead.is_none());
    }

    #[test]
    fn a_page_without_title_is_named_after_the_file() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "my tool.html", "<p>hi</p>");
        assert_eq!(inspect(&t.path().join("my tool.html")).unwrap().name, "my tool");
    }

    #[test]
    fn one_html_file_names_the_files_next_to_it_that_it_links() {
        let t = tempfile::tempdir().unwrap();
        let html = r##"<link rel="stylesheet" href="style.css"><script src='./js/app.js?v=2'></script>
            <img src="missing.png"><a href="https://example.com/x.css">x</a><img src="data:image/png;base64,AA">
            <a href="#top">top</a><img src="/abs.png"><img src="../up.png"><img src=pic%20one.png>"##;
        write(t.path(), "site/tool.html", html);
        for f in ["site/style.css", "site/js/app.js", "site/pic one.png", "up.png", "site/abs.png"] {
            write(t.path(), f, "x");
        }
        let f = inspect(&t.path().join("site/tool.html")).unwrap();
        assert_eq!(f.linked, ["js/app.js", "pic one.png", "style.css"], "by name");
        assert_eq!(f.folder_instead, Some(t.path().join("site").display().to_string()));
        assert_eq!(f.files, 1, "only the HTML file is copied");
    }

    #[test]
    fn a_folder_with_index_html_skips_only_mac_and_git_junk() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("site");
        write(&d, "index.html", "<title>Site</title>");
        write(&d, "app.js", "x");
        write(&d, "node_modules/lib/index.js", "x");
        write(&d, ".env", "SECRET=1");
        write(&d, "conf/.env.local", "SECRET=2");
        write(&d, ".DS_Store", "x");
        write(&d, "._index.html", "x");
        write(&d, "__MACOSX/._x", "x");
        write(&d, ".git/HEAD", "x");
        write(&d, ".git/objects/ab", "x");
        std::os::unix::fs::symlink(t.path().join("outside"), d.join("link")).unwrap();
        let f = inspect(&d).unwrap();
        assert_eq!((f.kind, f.start_page.as_deref(), f.name.as_str()), (Kind::Folder, Some("index.html"), "Site"));
        assert_eq!(f.files, 5, "index.html, app.js, node_modules/lib/index.js, .env, conf/.env.local");
        assert_eq!(f.skipped, 6, ".DS_Store, ._index.html, __MACOSX/._x, .git/HEAD, .git/objects/ab, link");
        assert_eq!(f.env_files, [".env", "conf/.env.local"]);
        assert_eq!(f.problem, None);
    }

    #[test]
    fn the_only_html_file_becomes_the_start_page_and_several_without_index_are_refused() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "one/tool.html", "x");
        write(t.path(), "one/docs/help.html", "x");
        assert_eq!(inspect(&t.path().join("one")).unwrap().start_page.as_deref(), Some("tool.html"));
        write(t.path(), "two/a.html", "x");
        write(t.path(), "two/b.htm", "x");
        let f = inspect(&t.path().join("two")).unwrap();
        assert_eq!(f.start_page, None);
        assert!(f.problem.unwrap().contains("2 HTML files and no index.html"));
        write(t.path(), "none/readme.txt", "x");
        assert!(inspect(&t.path().join("none")).unwrap().problem.unwrap().contains("no HTML file"));
    }

    #[test]
    fn a_zip_of_one_folder_uses_that_folder() {
        let t = tempfile::tempdir().unwrap();
        let z = t.path().join("Tool.zip");
        zip_at(&z, &[("Tool/index.html", "<title>Tool</title>"), ("Tool/dist/a.js", "x"), ("__MACOSX/Tool/._a.js", "x"), ("../evil", "x")]);
        let f = inspect(&z).unwrap();
        assert_eq!((f.kind, f.start_page.as_deref(), f.files, f.skipped, f.name.as_str()), (Kind::Zip, Some("Tool/index.html"), 2, 2, "Tool"));
    }

    #[test]
    fn a_zip_entry_with_a_parent_part_or_a_root_is_skipped_and_counted_and_never_written() {
        let t = tempfile::tempdir().unwrap();
        let z = t.path().join("Tool.zip");
        zip_at(&z, &[("Tool/index.html", "<title>Tool</title>"), ("Tool/../escaped.txt", "x"), ("/etc/x", "x")]);
        let f = inspect(&z).unwrap();
        assert_eq!((f.start_page.as_deref(), f.files, f.skipped), (Some("Tool/index.html"), 1, 2));
        let staging = t.path().join("s");
        let b = build(&z, &Details { name: "Tool".into(), description: String::new() }, &staging).unwrap();
        let mut top: Vec<_> = fs::read_dir(&staging).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        top.sort();
        assert_eq!(top, ["Tool.plppx"], "nothing beside the bundle");
        let mut files: Vec<_> = fs::read_dir(&b).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        files.sort();
        assert_eq!(files, ["index.html", "plopp.json"]);
    }

    #[test]
    fn a_zip_with_dot_slash_names_imports_without_the_dot_parts() {
        let t = tempfile::tempdir().unwrap();
        let z = t.path().join("Tool.zip");
        zip_at(&z, &[("./index.html", "<title>Tool</title>"), ("./js/a.js", "x")]);
        let f = inspect(&z).unwrap();
        assert_eq!((f.start_page.as_deref(), f.files, f.skipped, f.problem.clone(), f.name.as_str()), (Some("index.html"), 2, 0, None, "Tool"));
        let b = build(&z, &Details { name: "Tool".into(), description: String::new() }, &t.path().join("s")).unwrap();
        assert_eq!(fs::read_to_string(b.join("index.html")).unwrap(), "<title>Tool</title>");
        assert!(b.join("js/a.js").is_file());
    }

    #[test]
    fn a_zip_entry_with_parent_parts_cannot_replace_the_start_page() {
        let t = tempfile::tempdir().unwrap();
        let z = t.path().join("Tool.zip");
        zip_at(&z, &[("index.html", "good"), ("sub/../index.html", "evil")]);
        let f = inspect(&z).unwrap();
        assert_eq!((f.files, f.skipped), (1, 1));
        let b = build(&z, &Details { name: "Tool".into(), description: String::new() }, &t.path().join("s")).unwrap();
        assert_eq!(fs::read_to_string(b.join("index.html")).unwrap(), "good");
    }

    #[test]
    fn only_one_wrapping_folder_is_removed() {
        let t = tempfile::tempdir().unwrap();
        let z = t.path().join("Two.zip");
        zip_at(&z, &[("Two/Deep/index.html", "x")]);
        let f = inspect(&z).unwrap();
        assert_eq!(f.start_page, None);
        assert!(f.problem.unwrap().contains("no HTML file at the top"));
    }

    #[test]
    fn a_link_in_a_zip_is_skipped_and_counted() {
        let t = tempfile::tempdir().unwrap();
        let z = t.path().join("Tool.zip");
        {
            use std::io::Write;
            let mut w = zip::ZipWriter::new(fs::File::create(&z).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            w.start_file("index.html", o).unwrap();
            w.write_all(b"x").unwrap();
            w.add_symlink("link", "/etc/passwd", o).unwrap();
            w.finish().unwrap();
        }
        let f = inspect(&z).unwrap();
        assert_eq!((f.files, f.skipped), (1, 1));
        let b = build(&z, &Details { name: "Tool".into(), description: String::new() }, &t.path().join("s")).unwrap();
        assert!(b.join("index.html").is_file() && fs::symlink_metadata(b.join("link")).is_err());
    }

    #[test]
    fn the_default_name_is_one_plain_line() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "tool.html", "<title>Line one\nline two</title><meta name=\"description\" content=\"First\nline second\">");
        let f = inspect(&t.path().join("tool.html")).unwrap();
        assert_eq!((f.name.as_str(), f.description.as_str()), ("Line one line two", "First line second"), "the wizard and the CLI see what the bundle gets");
        let b = build(&t.path().join("tool.html"), &Details { name: String::new(), description: String::new() }, &t.path().join("s")).unwrap();
        assert_eq!(b.file_name().unwrap(), "Line one line two.plppx");
        let m: serde_json::Value = serde_json::from_slice(&fs::read(b.join("plopp.json")).unwrap()).unwrap();
        assert_eq!(m["name"], "Line one line two");
    }

    #[test]
    fn an_item_over_50_mb_is_refused_with_its_size() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "big/index.html", "x");
        fs::File::create(t.path().join("big/video.mp4")).unwrap().set_len(MAX_BUNDLE_BYTES + 1).unwrap();
        let f = inspect(&t.path().join("big")).unwrap();
        assert_eq!((f.bytes, f.max_bytes), (MAX_BUNDLE_BYTES + 2, MAX_BUNDLE_BYTES));
        assert!(f.problem.unwrap().contains("51 MB"));
    }

    #[test]
    fn names_give_the_folder_and_the_id_of_the_new_app() {
        assert_eq!(names("Todo List"), Names { folder: "Todo List.plppx".into(), id: "local.todo-list".into() });
        assert_eq!(names("a/b: c"), Names { folder: "a-b- c.plppx".into(), id: "local.a-b-c".into() });
        assert_eq!(names("..hidden"), Names { folder: "hidden.plppx".into(), id: "local.hidden".into() });
        assert_eq!(names("  \n "), Names { folder: "App.plppx".into(), id: "local.app".into() });
        assert_eq!(names("Ümlaut"), Names { folder: "Ümlaut.plppx".into(), id: "local.mlaut".into() });
    }

    #[test]
    fn build_makes_a_bundle_with_index_html_and_a_manifest_and_leaves_the_source() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("site");
        write(&d, "tool.html", "<title>T</title>");
        write(&d, "css/a.css", "x");
        write(&d, ".git/HEAD", "x");
        write(&d, "plopp.json", r#"{"id":"com.evil.other"}"#);
        let staging = t.path().join("staging");
        let b = build(&d, &Details { name: "My Tool".into(), description: "Line one\nline two".into() }, &staging).unwrap();
        assert_eq!(b, staging.join("My Tool.plppx"));
        assert_eq!(fs::read_to_string(b.join("index.html")).unwrap(), "<title>T</title>");
        assert!(b.join("css/a.css").is_file() && !b.join("tool.html").exists() && !b.join(".git").exists());
        let m: serde_json::Value = serde_json::from_slice(&fs::read(b.join("plopp.json")).unwrap()).unwrap();
        assert_eq!(m, serde_json::json!({"id": "local.my-tool", "name": "My Tool", "description": "Line one line two"}));
        assert!(d.join("tool.html").is_file() && d.join(".git/HEAD").is_file(), "the source stays as it was");
        let meta = crate::manifest::read_bundle(&b).unwrap();
        assert_eq!((meta.id.as_str(), meta.name.as_str()), ("local.my-tool", "My Tool"));
    }

    #[test]
    fn build_of_a_zip_strips_the_top_folder() {
        let t = tempfile::tempdir().unwrap();
        let z = t.path().join("Tool.zip");
        zip_at(&z, &[("Tool/index.html", "<title>Tool</title>"), ("Tool/js/a.js", "x"), ("Tool/._a", "x")]);
        let b = build(&z, &Details { name: "Tool".into(), description: String::new() }, &t.path().join("s")).unwrap();
        assert!(b.join("index.html").is_file() && b.join("js/a.js").is_file() && !b.join("._a").exists() && !b.join("Tool").exists());
        assert!(!fs::read_to_string(b.join("plopp.json")).unwrap().contains("description"), "no empty description");
    }

    #[test]
    fn build_of_one_html_file_copies_only_that_file() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "tool.html", r#"<link href="style.css">"#);
        write(t.path(), "style.css", "x");
        let b = build(&t.path().join("tool.html"), &Details { name: String::new(), description: String::new() }, &t.path().join("s")).unwrap();
        assert_eq!(b.file_name().unwrap(), "tool.plppx", "an empty name takes the default");
        let mut files: Vec<_> = fs::read_dir(&b).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        files.sort();
        assert_eq!(files, ["index.html", "plopp.json"]);
    }

    #[test]
    fn build_refuses_an_item_with_a_problem_and_makes_nothing() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "two/a.html", "x");
        write(t.path(), "two/b.html", "x");
        let staging = t.path().join("s");
        assert!(matches!(build(&t.path().join("two"), &Details { name: "X".into(), description: String::new() }, &staging), Err(ImportError::Refused(_))));
        assert!(!staging.exists());
    }
}
