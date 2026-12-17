//! `plopp new <name> [--template todo|notes|blank]`: a new bundle in the current folder.
use crate::fail::Fail;
use plopp_kit::import::names;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, clap::ValueEnum)]
pub enum Template {
    Todo,
    Notes,
    Blank,
}

impl Template {
    fn page(self) -> &'static str {
        match self {
            Template::Todo => include_str!("../templates/todo/index.html"),
            Template::Notes => include_str!("../templates/notes/index.html"),
            Template::Blank => include_str!("../templates/blank/index.html"),
        }
    }
}

/// `<` `>` `&` `"` `'` as entities: the name goes into the page's text and `<title>`.
fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// Makes `<dir>/<Name>.plppx` with `index.html` and `plopp.json` (id `local.<name>`, version 1.0.0).
/// Refuses a folder that is already there. Answers `{"path","id","name"}`.
pub fn new(dir: &Path, name: &str, template: Template) -> Result<Value, Fail> {
    // One typed `.plppx` (any case) is the bundle's extension, not part of its name.
    let name = match name.len().checked_sub(6) {
        Some(i) if name.is_char_boundary(i) && name[i..].eq_ignore_ascii_case(".plppx") => &name[..i],
        _ => name,
    };
    let n = names(name);
    let shown = n.folder.trim_end_matches(".plppx").to_string();
    let bundle = dir.join(&n.folder);
    if bundle.exists() {
        return Err(Fail::new("exists", format!("{} is already there; choose another name", bundle.display())));
    }
    // Made under a hidden name and renamed: a half-made bundle is never seen (Plopp's watcher, a second `new`).
    let part = dir.join(format!(".{}.part", n.folder));
    let _ = fs::remove_dir_all(&part);
    fs::create_dir_all(&part)?;
    fs::write(part.join("index.html"), template.page().replace("{{name}}", &html_escape(&shown)))?;
    let manifest = json!({
        "$schema": "https://plopp.app/schema/manifest.v1.json",
        "id": n.id,
        "name": shown,
        "description": "",
        "version": "1.0.0",
    });
    fs::write(part.join("plopp.json"), serde_json::to_string_pretty(&manifest).expect("JSON") + "\n")?;
    fs::rename(&part, &bundle)?;
    Ok(json!({ "path": bundle.display().to_string(), "id": n.id, "name": shown }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_makes_a_bundle_that_reads_back_with_the_same_id_and_name() {
        let t = tempfile::tempdir().unwrap();
        for (template, name) in [(Template::Todo, "Unit Tool"), (Template::Notes, "Notes"), (Template::Blank, "A <b> & \"c\"")] {
            let out = new(t.path(), name, template).unwrap();
            let meta = plopp_kit::read_bundle(Path::new(out["path"].as_str().unwrap())).unwrap();
            assert_eq!(meta.id, out["id"], "{name}");
            assert_eq!(meta.name, out["name"]);
            assert_eq!(meta.version.as_deref(), Some("1.0.0"));
        }
        assert_eq!(new(t.path(), "Unit Tool", Template::Blank).unwrap_err().code, "exists");
        let hidden: Vec<_> = fs::read_dir(t.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with('.')).collect();
        assert!(hidden.is_empty(), "no half-made bundle is left: {hidden:?}");
    }

    #[test]
    fn one_typed_plppx_suffix_is_not_part_of_the_name() {
        let t = tempfile::tempdir().unwrap();
        for typed in ["Todo.plppx", "Todo.PLPPX"] {
            let out = new(t.path(), typed, Template::Blank).unwrap();
            assert_eq!(out["id"], "local.todo", "{typed}");
            assert_eq!(out["name"], "Todo", "{typed}");
            assert_eq!(Path::new(out["path"].as_str().unwrap()).file_name().unwrap(), "Todo.plppx", "{typed}");
            fs::remove_dir_all(out["path"].as_str().unwrap()).unwrap();
        }
    }

    #[test]
    fn the_name_is_escaped_in_the_page() {
        let t = tempfile::tempdir().unwrap();
        let out = new(t.path(), "Tom & <Jerry>", Template::Blank).unwrap();
        let page = fs::read_to_string(Path::new(out["path"].as_str().unwrap()).join("index.html")).unwrap();
        assert!(page.contains("<title>Tom &amp; &lt;Jerry&gt;</title>"), "{page}");
        assert!(!page.contains("{{name}}"));
    }

    #[test]
    fn every_template_has_the_guard() {
        for t in [Template::Todo, Template::Notes, Template::Blank] {
            assert!(t.page().contains("if (!window.plopp)") && t.page().contains("https://plopp.app"));
        }
    }
}
