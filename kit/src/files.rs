use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::RwLock;
use std::time::UNIX_EPOCH;

/// One item of `plopp.files.list`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub modified: String,
}

#[derive(Debug, thiserror::Error)]
pub enum FilesError {
    #[error("\"{0}\" is outside the app's folders")]
    Outside(String),
    #[error("the folder \"{0}\" is not granted; ask with plopp.files.pick(\"{0}\")")]
    NotGranted(String),
    #[error("the top of a folder cannot be written or removed")]
    IsRoot,
    #[error("\"{0}\" is in Plopp's library or settings folder; apps cannot read or change it")]
    Protected(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// `plopp.files` for one app: its own area (`.data/<app-id>/files/`) and the folders the
/// user granted. App paths use `/`; `@<folder-id>/…` addresses a granted folder, anything else the area.
pub struct Files {
    area: PathBuf,
    grants: RwLock<HashMap<String, PathBuf>>,
    /// Folders no granted folder may reach (the library and Plopp's support folder), as real paths.
    protected: Vec<PathBuf>,
}

impl Files {
    pub fn new(area: PathBuf, grants: HashMap<String, PathBuf>) -> Self {
        Self { area, grants: RwLock::new(grants), protected: Vec::new() }
    }
    /// No path through a granted folder may reach `dirs`: not through a
    /// granted parent such as the home folder, a link, a grant from before, or one made before a library
    /// change. The app's own area may be inside them.
    pub fn protect(mut self, dirs: &[PathBuf]) -> Self {
        self.protected = dirs.iter().map(|d| real(d)).collect();
        self
    }
    pub fn grant(&self, folder_id: &str, path: PathBuf) {
        self.grants.write().unwrap().insert(folder_id.to_string(), path);
    }
    pub fn revoke(&self, folder_id: &str) {
        self.grants.write().unwrap().remove(folder_id);
    }

    /// Returns (canonical base, target). Rejects `..` and any existing part of the path that is a
    /// symlink resolving outside the base (also dangling ones), so nothing is read or written outside.
    fn resolve(&self, path: &str) -> Result<(PathBuf, PathBuf), FilesError> {
        let granted = path.starts_with('@');
        let (base, rest) = match path.strip_prefix('@') {
            Some(p) => {
                let (id, rest) = p.split_once('/').unwrap_or((p, ""));
                let base = self.grants.read().unwrap().get(id).cloned().ok_or_else(|| FilesError::NotGranted(id.to_string()))?;
                (base, rest)
            }
            None => {
                fs::create_dir_all(&self.area)?;
                (self.area.clone(), path)
            }
        };
        let base = base.canonicalize()?;
        let mut target = base.clone();
        let mut exists = true;
        for part in rest.split('/') {
            match part {
                "" | "." => continue,
                ".." => return Err(FilesError::Outside(path.to_string())),
                _ => target.push(part),
            }
            if !exists {
                continue;
            }
            match fs::symlink_metadata(&target) {
                Err(_) => exists = false,
                Ok(m) if m.file_type().is_symlink() => {
                    if !target.canonicalize().is_ok_and(|real| real.starts_with(&base)) {
                        return Err(FilesError::Outside(path.to_string()));
                    }
                }
                Ok(_) => {}
            }
        }
        if granted {
            let at = real(&target);
            if self.protected.iter().any(|d| at.starts_with(d)) {
                return Err(FilesError::Protected(path.to_string()));
            }
        }
        Ok((base, target))
    }

    pub fn list(&self, path: &str) -> Result<Vec<Entry>, FilesError> {
        let (base, dir) = self.resolve(path)?;
        let mut out = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let p = entry?.path();
            // Symlinks are listed only when they stay inside the folder.
            if !p.canonicalize().is_ok_and(|real| real.starts_with(&base)) {
                continue;
            }
            let m = fs::metadata(&p)?;
            let secs = m.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
            out.push(Entry {
                name: p.file_name().unwrap().to_string_lossy().into_owned(),
                dir: m.is_dir(),
                size: if m.is_dir() { 0 } else { m.len() },
                modified: iso8601(secs),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }
    pub fn read(&self, path: &str) -> Result<Vec<u8>, FilesError> {
        let (_, target) = self.resolve(path)?;
        Ok(fs::read(target)?)
    }
    pub fn write(&self, path: &str, bytes: &[u8]) -> Result<(), FilesError> {
        let (base, target) = self.resolve(path)?;
        if target == base {
            return Err(FilesError::IsRoot);
        }
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)?;
        }
        Ok(fs::write(target, bytes)?)
    }
    /// Removes a file, a symlink (not its target) or a folder with its contents.
    pub fn remove(&self, path: &str) -> Result<(), FilesError> {
        let (base, target) = self.resolve(path)?;
        if target == base {
            return Err(FilesError::IsRoot);
        }
        // A folder that holds the library or Plopp's settings folder goes with them: refused.
        if path.starts_with('@') && fs::symlink_metadata(&target)?.is_dir() {
            let at = real(&target);
            if self.protected.iter().any(|d| d.starts_with(&at)) {
                return Err(FilesError::Protected(path.to_string()));
            }
        }
        if fs::symlink_metadata(&target)?.is_dir() {
            fs::remove_dir_all(target)?;
        } else {
            fs::remove_file(target)?;
        }
        Ok(())
    }
}

/// Unix seconds as `YYYY-MM-DDTHH:MM:SSZ` (UTC), using H. Hinnant's `civil_from_days`.
pub(crate) fn iso8601(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Whether `folder` is the library folder or inside it (a bundle, an app's data), also through a link:
/// such a folder cannot be granted. `Files::protect` guards the rest.
pub fn inside_library(folder: &std::path::Path, library: &std::path::Path) -> bool {
    real(folder).starts_with(real(library))
}

/// The real path of `p`: its deepest existing part with links resolved, then the rest as written. macOS's
/// `/System/Volumes/Data` firmlink prefix is taken off, so both spellings of a folder compare equal.
fn real(p: &std::path::Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = p;
    let base = loop {
        if let Ok(c) = fs::canonicalize(at) {
            break c;
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                at = parent;
            }
            _ => break at.to_path_buf(),
        }
    };
    let mut out = match base.strip_prefix("/System/Volumes/Data") {
        Ok(r) if !r.as_os_str().is_empty() => std::path::Path::new("/").join(r),
        _ => base,
    };
    out.extend(rest.iter().rev());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_folder_in_the_library_is_inside_it_also_through_a_link() {
        let t = tempfile::tempdir().unwrap();
        let lib = t.path().join("Plopp");
        fs::create_dir_all(lib.join("Todo.plppx/sub")).unwrap();
        fs::create_dir_all(t.path().join("Plopp2")).unwrap();
        fs::create_dir_all(t.path().join("Exports")).unwrap();
        symlink(lib.join("Todo.plppx"), t.path().join("link")).unwrap();
        for inside in [lib.clone(), lib.join("Todo.plppx"), lib.join("Todo.plppx/sub"), t.path().join("link")] {
            assert!(inside_library(&inside, &lib), "{inside:?}");
        }
        for outside in [t.path().join("Plopp2"), t.path().join("Exports"), t.path().to_path_buf()] {
            assert!(!inside_library(&outside, &lib), "{outside:?}");
        }
    }

    fn setup() -> (tempfile::TempDir, Files) {
        let t = tempfile::tempdir().unwrap();
        let f = Files::new(t.path().join("data/files"), HashMap::new());
        (t, f)
    }

    fn is_outside<T>(r: Result<T, FilesError>) -> bool {
        matches!(r, Err(FilesError::Outside(_)))
    }

    #[test]
    fn write_read_list_remove_in_the_app_area() {
        let (t, f) = setup();
        f.write("notes/a.txt", b"hello").unwrap();
        assert_eq!(fs::read(t.path().join("data/files/notes/a.txt")).unwrap(), b"hello");
        assert_eq!(f.read("notes/a.txt").unwrap(), b"hello");
        let top = f.list("").unwrap();
        assert_eq!((top.len(), top[0].name.as_str(), top[0].dir), (1, "notes", true));
        let notes = f.list("notes").unwrap();
        assert_eq!((notes[0].name.as_str(), notes[0].dir, notes[0].size), ("a.txt", false, 5));
        assert!(notes[0].modified.ends_with('Z') && notes[0].modified.len() == 20, "{}", notes[0].modified);
        f.remove("notes").unwrap();
        assert!(f.list("").unwrap().is_empty());
        assert!(matches!(f.read("notes/a.txt"), Err(FilesError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound));
    }

    #[test]
    fn dot_dot_is_rejected_and_a_leading_slash_stays_inside() {
        let (t, f) = setup();
        for p in ["../x", "a/../../x", "notes/.."] {
            assert!(is_outside(f.write(p, b"x")), "{p}");
        }
        f.write("/etc/passwd", b"x").unwrap();
        assert!(t.path().join("data/files/etc/passwd").is_file());
    }

    #[test]
    fn symlinks_that_leave_the_area_are_rejected() {
        let (t, f) = setup();
        let area = t.path().join("data/files");
        fs::create_dir_all(&area).unwrap();
        let secret = t.path().join("secret");
        fs::create_dir_all(&secret).unwrap();
        fs::write(secret.join("key.txt"), "secret").unwrap();
        symlink(&secret, area.join("out")).unwrap();
        symlink(secret.join("planted.txt"), area.join("dangling")).unwrap();
        assert!(is_outside(f.read("out/key.txt")));
        assert!(is_outside(f.write("out/new.txt", b"x")));
        assert!(is_outside(f.write("dangling", b"x")));
        assert!(!secret.join("new.txt").exists() && !secret.join("planted.txt").exists());
        assert!(is_outside(f.list("out")));
        assert!(f.list("").unwrap().is_empty(), "links that leave the area are not listed");
    }

    #[test]
    fn symlinks_inside_the_area_work() {
        let (t, f) = setup();
        f.write("real/f.txt", b"in").unwrap();
        symlink(t.path().join("data/files/real"), t.path().join("data/files/alias")).unwrap();
        assert_eq!(f.read("alias/f.txt").unwrap(), b"in");
        let names: Vec<_> = f.list("").unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["alias", "real"]);
    }

    #[test]
    fn granted_folders_are_reached_with_their_id() {
        let (t, f) = setup();
        let exports = t.path().join("Exports");
        fs::create_dir_all(&exports).unwrap();
        assert!(matches!(f.write("@exports/r.csv", b"a,b"), Err(FilesError::NotGranted(id)) if id == "exports"));
        f.grant("exports", exports.clone());
        f.write("@exports/2026/r.csv", b"a,b").unwrap();
        assert_eq!(fs::read(exports.join("2026/r.csv")).unwrap(), b"a,b");
        assert_eq!(f.list("@exports").unwrap()[0].name, "2026");
        assert!(is_outside(f.read("@exports/../data/files")));
        f.revoke("exports");
        assert!(matches!(f.read("@exports/2026/r.csv"), Err(FilesError::NotGranted(_))));
    }

    #[test]
    fn granted_folders_never_reach_the_library_or_the_settings_folder() {
        let t = tempfile::tempdir().unwrap();
        let (lib, support) = (t.path().join("Plopp"), t.path().join("support"));
        fs::create_dir_all(lib.join("Todo.plppx")).unwrap();
        fs::write(lib.join("Todo.plppx/index.html"), "app").unwrap();
        fs::create_dir_all(&support).unwrap();
        fs::write(support.join("settings.json"), "{}").unwrap();
        fs::create_dir_all(t.path().join("Work")).unwrap();
        symlink(lib.join("Todo.plppx"), t.path().join("Work/todo")).unwrap();
        // The app's own area is in the library (`.data/<id>/files`) and stays usable.
        let f = Files::new(lib.join(".data/com.x.a/files"), HashMap::new()).protect(&[lib.clone(), support.clone()]);
        f.write("own.txt", b"ok").unwrap();
        // A parent of the library (as the home folder), a link in a granted folder, a grant from before into
        // the support folder.
        f.grant("home", t.path().to_path_buf());
        f.grant("old", support.clone());
        for p in ["@home/Plopp/Todo.plppx/index.html", "@home/Plopp/new.txt", "@home/support/settings.json", "@home/Work/todo/index.html", "@old/settings.json"] {
            assert!(matches!(f.write(p, b"changed"), Err(FilesError::Protected(_))), "write {p}");
            assert!(matches!(f.read(p), Err(FilesError::Protected(_))), "read {p}");
        }
        assert!(matches!(f.list("@home/Plopp"), Err(FilesError::Protected(_))));
        assert!(matches!(f.remove("@home/Plopp/Todo.plppx"), Err(FilesError::Protected(_))));
        assert_eq!(fs::read_to_string(lib.join("Todo.plppx/index.html")).unwrap(), "app", "the bundle is not changed");
        assert_eq!(fs::read_to_string(support.join("settings.json")).unwrap(), "{}");
        f.write("@home/Work/r.csv", b"a,b").unwrap();
        assert_eq!(fs::read(t.path().join("Work/r.csv")).unwrap(), b"a,b", "the rest of a granted folder works");
        // A folder that holds the library or the support folder cannot be removed either.
        for p in ["@home/Plopp", "@home/support"] {
            assert!(matches!(f.remove(p), Err(FilesError::Protected(_))), "remove {p}");
        }
        let holder = Files::new(t.path().join("own"), HashMap::new()).protect(&[lib.clone(), support.clone()]);
        holder.grant("top", t.path().parent().unwrap().to_path_buf());
        let name = t.path().file_name().unwrap().to_string_lossy().into_owned();
        assert!(matches!(holder.remove(&format!("@top/{name}")), Err(FilesError::Protected(_))), "a parent of both");
        assert!(lib.exists() && support.exists());
        f.remove("@home/Work").unwrap();
        assert!(!t.path().join("Work").exists(), "other folders can be removed");
    }

    #[test]
    fn the_top_of_a_folder_cannot_be_written_or_removed() {
        let (t, f) = setup();
        f.grant("exports", t.path().to_path_buf());
        for p in ["", "/", ".", "@exports", "@exports/"] {
            assert!(matches!(f.remove(p), Err(FilesError::IsRoot)), "{p}");
            assert!(matches!(f.write(p, b"x"), Err(FilesError::IsRoot)), "{p}");
        }
    }

    #[test]
    fn iso8601_formats_utc() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso8601(1_709_251_199), "2024-02-29T23:59:59Z");
        assert_eq!(iso8601(1_791_590_400), "2026-10-10T00:00:00Z");
    }
}
