//! `schema/manifest.v1.json` is the published description of `plopp.json`. This test keeps it
//! equal to the rules of `read_bundle`: each manifest below goes through the schema and through `read_bundle`,
//! and both must give the answer written next to it.

use plopp_kit::{read_bundle, BundleError};
use serde_json::Value;
use std::path::Path;

fn schema() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../schema/manifest.v1.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).expect("the schema is JSON")
}

/// What Plopp does with this text as `plopp.json`: Ok, or the error of a bad manifest.
fn plopp_accepts(dir: &Path, n: usize, manifest: &str) -> bool {
    let b = dir.join(format!("case{n}.plppx"));
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(b.join("index.html"), "<title>T</title>").unwrap();
    std::fs::write(b.join("plopp.json"), manifest).unwrap();
    match read_bundle(&b) {
        Ok(_) => true,
        Err(BundleError::BadManifest(_) | BundleError::BadId(_)) => false,
        Err(e) => panic!("case {n}: unexpected error {e}"),
    }
}

const OK: bool = true;
const BAD: bool = false;

fn cases() -> Vec<(bool, String)> {
    let id = |s: &str| format!(r#"{{"id": {}}}"#, serde_json::to_string(s).unwrap());
    let mut c: Vec<(bool, String)> = vec![
        // whole manifests
        (OK, "{}".into()),
        (OK, r#"{
            "$schema": "https://plopp.app/schema/manifest.v1.json",
            "id": "com.example.todo", "name": "Todo", "description": "Tasks for the week", "version": "1.0.0",
            "icon": "icon.png",
            "actions": [{ "id": "add", "title": "Add Task…", "argument": { "label": "Task" } }, { "id": "clear", "title": "Clear Done Tasks" }],
            "widgets": [{ "id": "open", "title": "Open tasks", "size": "medium", "page": "widgets/open.html" }],
            "folders": [{ "id": "exports", "reason": "Save CSV exports" }] }"#.into()),
        (OK, r#"{"actions": [], "widgets": [], "folders": []}"#.into()),
        (BAD, "null".into()),
        (BAD, "[]".into()),
        (BAD, r#""com.example.todo""#.into()),
        (BAD, "1".into()),
        // null is the same as a missing key for the text keys and for argument
        (OK, r#"{"id": null, "name": null, "description": null, "version": null, "icon": null}"#.into()),
        (OK, r#"{"actions": [{"id": "a", "title": "A", "argument": null}]}"#.into()),
        (BAD, r#"{"actions": null}"#.into()),
        (BAD, r#"{"widgets": null}"#.into()),
        (BAD, r#"{"folders": null}"#.into()),
        // other keys are allowed (plopp validate warns about them at the top level)
        (OK, r#"{"nmae": "typo", "author": {"x": 1}}"#.into()),
        (OK, r#"{"folders": [{"id": "e", "reason": "R", "extra": 1}], "actions": [{"id": "a", "title": "A", "argument": {"label": "L", "x": 2}, "y": 3}],
                 "widgets": [{"id": "w", "title": "W", "size": "small", "page": "w.html", "z": 4}]}"#.into()),
        // wrong types of the text keys
        (BAD, r#"{"id": 5}"#.into()),
        (BAD, r#"{"name": 5}"#.into()),
        (BAD, r#"{"description": true}"#.into()),
        (BAD, r#"{"version": 1.0}"#.into()),
        (BAD, r#"{"icon": ["icon.png"]}"#.into()),
        // folders
        (BAD, r#"{"folders": {"id": "e", "reason": "R"}}"#.into()),
        (BAD, r#"{"folders": ["exports"]}"#.into()),
        (BAD, r#"{"folders": [{"id": "e"}]}"#.into()),
        (BAD, r#"{"folders": [{"reason": "R"}]}"#.into()),
        (BAD, r#"{"folders": [{"id": "e", "reason": null}]}"#.into()),
        (BAD, r#"{"folders": [{"id": 1, "reason": "R"}]}"#.into()),
        // actions
        (BAD, r#"{"actions": [{"id": "a"}]}"#.into()),
        (BAD, r#"{"actions": [{"title": "A"}]}"#.into()),
        (BAD, r#"{"actions": [{"id": "a", "title": "A", "argument": {}}]}"#.into()),
        (BAD, r#"{"actions": [{"id": "a", "title": "A", "argument": "Task"}]}"#.into()),
        (BAD, r#"{"actions": [{"id": "a", "title": "A", "argument": {"label": 1}}]}"#.into()),
        // widgets
        (OK, r#"{"widgets": [{"id": "w", "title": "W", "size": "small", "page": "w.html"}]}"#.into()),
        (BAD, r#"{"widgets": [{"id": "w", "title": "W", "size": "large", "page": "w.html"}]}"#.into()),
        (BAD, r#"{"widgets": [{"id": "w", "title": "W", "size": "Small", "page": "w.html"}]}"#.into()),
        (BAD, r#"{"widgets": [{"id": "w", "title": "W", "page": "w.html"}]}"#.into()),
        (BAD, r#"{"widgets": [{"id": "w", "title": "W", "size": "small"}]}"#.into()),
        (BAD, r#"{"widgets": [{"id": "w", "size": "small", "page": "w.html"}]}"#.into()),
        (BAD, r#"{"widgets": [{"title": "W", "size": "small", "page": "w.html"}]}"#.into()),
    ];
    // website
    let site = |url: &str, domains: &str| format!(r#"{{"website": {{"url": {}, "domains": {domains}}}}}"#, serde_json::to_string(url).unwrap());
    c.push((OK, r#"{"website": null}"#.into()));
    c.push((OK, r#"{"website": {"url": "https://linear.app"}}"#.into()));
    c.push((BAD, r#"{"website": {}}"#.into()));
    c.push((BAD, r#"{"website": "https://linear.app"}"#.into()));
    c.push((BAD, r#"{"website": {"url": "https://linear.app", "domains": null}}"#.into()));
    for ok in ["https://linear.app/", "http://localhost:3000/a?b=c#d", "https://example.com?q=a@b", "http://10.0.0.5", "http://[::1]:3000/"] {
        c.push((OK, site(ok, "[]")));
    }
    for bad in ["", "linear.app", "ftp://linear.app/", "javascript:alert(1)", "https://", "https://me@example.com/", "https://me:pw@example.com", "https://@linear.app/", "https://lin ear.app/", "https://linear.app\\x", "HTTPS://linear.app"] {
        c.push((BAD, site(bad, "[]")));
    }
    for ok in ["linear.app", "localhost", "10.0.0.5", "a--b.c", "xn--mnchen-3ya.de"] {
        c.push((OK, site("https://x.y", &format!("[\"{ok}\"]"))));
    }
    for bad in ["", "*.linear.app", "Linear.app", ".linear.app", "linear.app.", "a..b", "-a.b", "a-.b", "a_b.c", "linear.app/x", "linear.app:80", "münchen.de"] {
        c.push((BAD, site("https://x.y", &format!("[\"{bad}\"]"))));
    }
    // ids: lowercase reverse-domain, 2 or more parts, at most 128 characters
    for ok in ["com.example.todo", "local.todo", "app.plopp.my-tool", "a1.b2", "1.2", "a--b.c", "x.y.z.w"] {
        c.push((OK, id(ok)));
    }
    c.push((OK, id(&format!("a.{}", "b".repeat(126)))));
    c.push((BAD, id(&format!("a.{}", "b".repeat(127)))));
    for bad in ["", "todo", "Com.Example", "com..x", ".com.x", "com.x.", "com.-x", "com.x-", "com.ex ample", "com.exämple", "com_x.y", "com/x.y"] {
        c.push((BAD, id(bad)));
    }
    c
}

#[test]
fn the_schema_is_a_2020_12_schema_with_its_published_id() {
    let s = schema();
    assert!(jsonschema::meta::is_valid(&s), "{:?}", jsonschema::meta::validate(&s).err());
    assert_eq!(s["$schema"], "https://json-schema.org/draft/2020-12/schema");
    assert_eq!(s["$id"], "https://plopp.app/schema/manifest.v1.json");
}

#[test]
fn the_schema_and_plopp_agree_on_every_case() {
    let validator = jsonschema::validator_for(&schema()).expect("the schema compiles");
    let t = tempfile::tempdir().unwrap();
    let mut wrong = Vec::new();
    for (n, (expected, text)) in cases().into_iter().enumerate() {
        let value: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("case {n} is not JSON: {e}"));
        let by_schema = validator.is_valid(&value);
        let by_plopp = plopp_accepts(t.path(), n, &text);
        if by_schema != expected || by_plopp != expected {
            wrong.push(format!("case {n}: expected {expected}, schema {by_schema}, plopp {by_plopp}: {text}"));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// The one rule where the schema is stricter on purpose: Plopp does not read `$schema`, editors want a URL.
#[test]
fn only_the_schema_asks_that_dollar_schema_is_a_string() {
    let validator = jsonschema::validator_for(&schema()).unwrap();
    let t = tempfile::tempdir().unwrap();
    let text = r#"{"$schema": 5}"#;
    assert!(!validator.is_valid(&serde_json::from_str(text).unwrap()));
    assert!(plopp_accepts(t.path(), 0, text));
}
