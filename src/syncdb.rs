//! Fast reader for pacman's sync databases.
//!
//! libalpm needs about a second to inflate and parse the official repos, much
//! of it for signatures we never show. We unpack a database once, keep only the
//! fields we display, and cache that text until the database file changes.
//!
//! The cached text is the original `desc` format, entries separated by NUL.

use crate::archive::{self, Source};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

/// Bump when `KEEP` or the layout changes.
const VERSION: u32 = 1;

const KEEP: &[&str] = &[
    "NAME", "VERSION", "DESC", "CSIZE", "ISIZE", "URL", "LICENSE", "GROUPS", "BUILDDATE",
    "PACKAGER", "DEPENDS", "OPTDEPENDS", "PROVIDES", "CONFLICTS", "REPLACES",
];

/// Load a database, through the cache when it is current.
pub fn load(db: &Path, cache: Option<&Path>) -> Result<String, String> {
    let meta = match fs::metadata(db) {
        Ok(m) => m,
        // Configured but never synced: nothing to show yet.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(format!("{}: {e}", db.display())),
    };
    let stamp = format!("{VERSION} {}.{} {}\0", meta.mtime(), meta.mtime_nsec(), meta.size());
    let file = cache.zip(db.file_stem()).map(|(c, n)| c.join(n).with_extension("idx"));
    if let Some(mut text) = file.as_ref().and_then(|f| fs::read_to_string(f).ok())
        && text.starts_with(&stamp)
    {
        text.drain(..stamp.len());
        return Ok(text);
    }
    let text = unpack(db)?;
    if let Some(f) = file {
        // Best effort, and atomic so that a reader never sees half a file.
        let tmp = f.with_extension(format!("{}.tmp", std::process::id()));
        let _ = fs::create_dir_all(f.parent().unwrap_or(Path::new("/")))
            .and_then(|_| fs::write(&tmp, [stamp.as_bytes(), text.as_bytes()].concat()))
            .and_then(|_| fs::rename(&tmp, &f));
    }
    Ok(text)
}

/// Entries of a loaded database.
pub fn entries(text: &str) -> impl Iterator<Item = Entry<'_>> {
    text.split_terminator('\0').map(Entry)
}

pub fn find<'a>(text: &'a str, name: &str) -> Option<Entry<'a>> {
    entries(text).find(|e| e.get("NAME") == name)
}

#[derive(Clone, Copy)]
pub struct Entry<'a>(&'a str);

impl<'a> Entry<'a> {
    /// (key, newline separated values) of each section.
    pub fn sections(self) -> impl Iterator<Item = (&'a str, &'a str)> {
        self.0.split("\n\n").filter_map(|s| {
            let (key, value) = s.trim_matches('\n').split_once('\n')?;
            Some((key.strip_prefix('%')?.strip_suffix('%')?, value))
        })
    }

    pub fn get(self, key: &str) -> &'a str {
        self.sections().find(|(k, _)| *k == key).map_or("", |(_, v)| v)
    }
}

/// Append the fields worth keeping from a `desc` file.
fn slim(desc: &str, out: &mut String) {
    let start = out.len();
    for (key, value) in Entry(desc).sections() {
        if KEEP.contains(&key) {
            out.extend(["%", key, "%\n", value, "\n\n"]);
        }
    }
    if out.len() > start {
        out.push('\0');
    }
}

fn unpack(db: &Path) -> Result<String, String> {
    let mut out = String::new();
    archive::each(Source::File(db), usize::MAX - 1, |i| {
        if i.path.ends_with("/desc") {
            slim(&String::from_utf8_lossy(i.data).replace('\0', ""), &mut out);
        }
        true
    })
    .map_err(|e| format!("{}: {e}", db.display()))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slims_and_finds_entries() {
        let mut t = String::new();
        slim("%FILENAME%\nf\n\n%NAME%\na\n\n%PGPSIG%\nzzz\n\n%DEPENDS%\nx\ny>=1\n\n", &mut t);
        slim("%NAME%\nab\n\n%VERSION%\n2\n", &mut t);
        slim("", &mut t);
        assert!(!t.contains("zzz") && !t.contains("FILENAME"));
        assert_eq!(entries(&t).count(), 2);
        assert_eq!(find(&t, "a").unwrap().get("DEPENDS"), "x\ny>=1");
        assert_eq!(find(&t, "ab").unwrap().get("VERSION"), "2");
        assert!(find(&t, "b").is_none());
    }

    /// Our reader must agree with libalpm on the databases of this machine.
    #[test]
    fn agrees_with_libalpm() {
        let h = alpm::Alpm::new("/", "/var/lib/pacman/").unwrap();
        for repo in ["core", "multilib"] {
            let path = format!("/var/lib/pacman/sync/{repo}.db");
            if !Path::new(&path).exists() {
                continue;
            }
            let text = load(Path::new(&path), None).unwrap();
            let db = h.register_syncdb(repo, alpm::SigLevel::NONE).unwrap();
            assert_eq!(entries(&text).count(), db.pkgs().len());
            for e in entries(&text) {
                let p = db.pkg(e.get("NAME")).unwrap();
                assert_eq!(e.get("VERSION"), p.version().as_str());
                assert_eq!(e.get("DESC"), p.desc().unwrap_or(""));
                assert_eq!(e.get("ISIZE"), p.isize().to_string());
                let deps: Vec<_> = p.depends().iter().map(|d| d.to_string()).collect();
                assert_eq!(e.get("DEPENDS").lines().collect::<Vec<_>>(), deps);
            }
        }
    }
}
