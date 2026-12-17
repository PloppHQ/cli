//! The text the CLI prints for people. `--json` prints the data instead (main.rs).
use crate::text::{plain, time_ago};
use crate::validate::Report;
use serde_json::Value;

fn s(v: &Value) -> String {
    plain(v.as_str().unwrap_or(""))
}

fn version(v: &Value) -> String {
    v.as_str().map(plain).unwrap_or_else(|| "without a version".into())
}

pub fn new(r: &Value) -> String {
    format!("Made {} ({}) at {}.\nNext: build it, then plopp validate, plopp dev, plopp add.\n", s(&r["name"]), s(&r["id"]), s(&r["path"]))
}

/// The answer of `add`: `{"status","id"}`.
pub fn add(r: &Value) -> String {
    let id = s(&r["id"]);
    match r["status"].as_str().unwrap_or("") {
        "added" => format!("Added {id} to Plopp.\n"),
        "unchanged" => format!("{id} is already in Plopp in this version; nothing was copied. Run again with --replace to copy it anyway (its data is kept).\n"),
        "replaced" => format!("Replaced {id}; its data is kept.\n"),
        "kept_both" => format!("Added the new copy as {id}; the other one stays.\n"),
        "in_library" => format!("{id} is in the library folder; Plopp has it now.\n"),
        other => format!("{id}: {}\n", plain(other)),
    }
}

/// The text for `exists` when `--replace` or `--keep-both` would help: built from `details`.
pub fn exists(details: &Value) -> String {
    format!(
        "{} is already in Plopp ({}); the new copy is {}. Run again with --replace (keeps the app's data) or --keep-both (adds it under a new id).",
        s(&details["id"]),
        version(&details["existing_version"]),
        version(&details["incoming_version"])
    )
}

/// Columns padded to their widest cell, two spaces apart; the last column is not padded.
fn table<const N: usize>(rows: &[[String; N]]) -> String {
    let width = |i: usize| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
    let mut out = String::new();
    for r in rows {
        let mut line = String::new();
        for (i, cell) in r.iter().enumerate() {
            if i + 1 < N {
                line.push_str(&format!("{cell:<w$}  ", w = width(i)));
            } else {
                line.push_str(cell);
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// The answer of `ls`: a table (name, id, version, last opened) and the problems of the last scan.
pub fn ls(r: &Value, now: i64) -> String {
    let empty = Vec::new();
    let apps = r["apps"].as_array().unwrap_or(&empty);
    let mut rows = vec![["NAME".to_string(), "ID".into(), "VERSION".into(), "OPENED".into()]];
    for a in apps {
        let opened = a["last_opened"].as_i64().map(|t| time_ago(t, now)).unwrap_or_else(|| "never".into());
        rows.push([s(&a["name"]), s(&a["id"]), a["version"].as_str().map(plain).unwrap_or_else(|| "-".into()), opened]);
    }
    let mut out = String::new();
    if apps.is_empty() {
        out.push_str("No apps in Plopp yet. Add one with plopp add <bundle>.\n");
    } else {
        out.push_str(&table(&rows));
    }
    let problems = r["problems"].as_array().unwrap_or(&empty);
    if !problems.is_empty() {
        out.push_str("\nNot in the library:\n");
        for p in problems {
            out.push_str(&format!("  {}: {}\n", s(&p["folder"]), s(&p["message"])));
        }
    }
    out
}

pub fn open(r: &Value) -> String {
    format!("Opened {} ({}) in Plopp.\n", s(&r["name"]), s(&r["id"]))
}

/// The answer of `hosts`: a table (name, address, status). This Mac first: the address other Macs use
/// while sharing is on, and Settings → Sharing's state; then the other hosts with their connection.
pub fn hosts(r: &Value) -> String {
    let empty = Vec::new();
    let mut rows = vec![["NAME".to_string(), "ADDRESS".into(), "STATUS".into()]];
    for h in r["hosts"].as_array().unwrap_or(&empty) {
        let (address, status) = if h["this_mac"] == true {
            (h["sharing"]["address"].as_str().map(plain).unwrap_or_else(|| "-".into()), sharing(&h["sharing"]))
        } else {
            (h["address"].as_str().map(plain).unwrap_or_else(|| "-".into()), connection(&h["connection"]))
        };
        rows.push([s(&h["name"]), address, status]);
    }
    table(&rows)
}

/// This Mac's sharing state (`sharing` in the answer of `hosts`). A state this CLI does not know is shown as its code.
fn sharing(v: &Value) -> String {
    match v["state"].as_str().unwrap_or("") {
        "off" => "sharing off".into(),
        "on" => "sharing on".into(),
        "no_address" => "sharing on, waiting for Tailscale".into(),
        "failed" => format!("sharing cannot start: {}", s(&v["message"])),
        other => format!("sharing: {}", plain(other)),
    }
}

/// Another host's connection (`connection` in the answer of `hosts`).
fn connection(v: &Value) -> String {
    match v["state"].as_str().unwrap_or("") {
        "connected" => "connected".into(),
        "checking" => "checking".into(),
        "not_connected" => format!(
            "not connected: {}",
            match v["reason"].as_str().unwrap_or("") {
                "not_reachable" => "not reachable".into(),
                "wrong_token" => "wrong token".into(),
                "not_plopp" => "does not answer as Plopp".into(),
                "other_version" => "other Plopp version; update Plopp on both Macs".into(),
                other => plain(other),
            }
        ),
        other => plain(other),
    }
}

pub fn validate(r: &Report) -> String {
    let mut out = String::new();
    let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    match &r.app {
        Some(m) if r.ok() => out.push_str(&format!("{} ({}) is a valid bundle", plain(&m.name), plain(&m.id))),
        Some(m) => out.push_str(&format!("{} ({}): {}", plain(&m.name), plain(&m.id), count(r.errors.len(), "error"))),
        None => out.push_str(&format!("Not a valid bundle: {}", count(r.errors.len(), "error"))),
    }
    if !r.warnings.is_empty() {
        out.push_str(&format!(", {}", count(r.warnings.len(), "warning")));
    }
    out.push_str(".\n");
    for (kind, list) in [("error", &r.errors), ("warning", &r.warnings)] {
        for f in list.iter() {
            let file = f.file.as_deref().map(|f| format!("{}: ", plain(f))).unwrap_or_default();
            out.push_str(&format!("{kind}: {file}{}\n", plain(&f.message)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn add_says_what_happened() {
        assert_eq!(add(&json!({"status": "added", "id": "com.x.a"})), "Added com.x.a to Plopp.\n");
        let same = add(&json!({"status": "unchanged", "id": "com.x.a"}));
        assert!(same.contains("nothing was copied") && same.contains("--replace"), "{same}");
        assert!(add(&json!({"status": "kept_both", "id": "com.x.a.copy2"})).contains("com.x.a.copy2"));
        let e = exists(&json!({"id": "com.x.a", "existing_version": "1.0", "incoming_version": null}));
        assert!(e.starts_with("com.x.a is already in Plopp (1.0); the new copy is without a version."), "{e}");
        assert!(e.contains("--replace") && e.contains("--keep-both"));
    }

    #[test]
    fn ls_prints_a_table_with_time_ago_and_the_problems() {
        let r = json!({"apps": [
            {"id": "com.x.todo", "name": "Todo", "version": "1.0", "last_opened": 1000 - 7200},
            {"id": "local.n", "name": "Notes\u{1b}[2J", "version": null, "last_opened": null}
        ], "problems": [{"folder": "Broken.plppx", "message": "the bundle has no index.html"}]});
        let out = ls(&r, 1000);
        assert_eq!(out, "NAME       ID          VERSION  OPENED\nTodo       com.x.todo  1.0      2 hours ago\nNotes [2J  local.n     -        never\n\nNot in the library:\n  Broken.plppx: the bundle has no index.html\n");
        assert!(ls(&json!({"apps": [], "problems": []}), 0).starts_with("No apps in Plopp yet."));
    }

    #[test]
    fn open_names_the_app() {
        assert_eq!(open(&json!({"id": "com.x.todo", "name": "Todo"})), "Opened Todo (com.x.todo) in Plopp.\n");
    }

    #[test]
    fn hosts_prints_a_table_with_this_macs_sharing_and_each_connection() {
        let r = json!({"hosts": [
            {"name": "This Mac", "this_mac": true, "connected": true, "sharing": {"state": "on", "address": "100.101.42.7:4747"}},
            {"id": "a1", "name": "Mac mini", "this_mac": false, "address": "mini.tail1234.ts.net:4747", "connected": true, "connection": {"state": "connected"}},
            {"id": "b2", "name": "Studio", "this_mac": false, "address": "100.64.0.9:4747", "connected": false, "connection": {"state": "checking"}}
        ]});
        assert_eq!(
            hosts(&r),
            "NAME      ADDRESS                    STATUS\n\
             This Mac  100.101.42.7:4747          sharing on\n\
             Mac mini  mini.tail1234.ts.net:4747  connected\n\
             Studio    100.64.0.9:4747            checking\n"
        );
    }

    #[test]
    fn hosts_names_every_sharing_state_and_every_reason() {
        let me = |sharing: Value| hosts(&json!({"hosts": [{"name": "This Mac", "this_mac": true, "connected": true, "sharing": sharing}]}));
        assert!(me(json!({"state": "off"})).ends_with("This Mac  -        sharing off\n"));
        assert!(me(json!({"state": "no_address"})).ends_with("-        sharing on, waiting for Tailscale\n"));
        assert!(me(json!({"state": "failed", "message": "port 4747 is in use\u{1b}[2J"})).ends_with("sharing cannot start: port 4747 is in use [2J\n"));
        assert!(me(json!({"state": "paused"})).ends_with("sharing: paused\n"), "a state from a newer Plopp shows as its code");
        let other = |connection: Value| hosts(&json!({"hosts": [{"id": "a1", "name": "M", "this_mac": false, "address": "h:1", "connected": false, "connection": connection}]}));
        for (reason, text) in [
            ("not_reachable", "not reachable"),
            ("wrong_token", "wrong token"),
            ("not_plopp", "does not answer as Plopp"),
            ("other_version", "other Plopp version; update Plopp on both Macs"),
            ("too_slow", "too_slow"),
        ] {
            assert!(other(json!({"state": "not_connected", "reason": reason})).ends_with(&format!("h:1      not connected: {text}\n")), "{reason}");
        }
        assert!(other(json!({"state": "asleep"})).ends_with("h:1      asleep\n"));
    }
}
