//! Everything that reads the pacman databases through libalpm.

use crate::{Msg, aur, lang::t, syncdb, tf};
use alpm::{Alpm, AlpmList, Dep, Package, PackageReason, SigLevel};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        mpsc::{Receiver, Sender},
    },
};

type Res<T> = Result<T, String>;

/// Repo label for installed packages that no sync database contains.
pub const FOREIGN: &str = "foreign";

#[derive(Clone, Debug)]
pub struct Pkg {
    pub name: String,
    pub ver: String,
    pub desc: String,
    /// Lowercased name and description, for matching.
    pub hay: String,
    pub repo: Arc<str>,
    pub isize: i64,
    /// Installed version (sync packages only).
    pub installed: Option<String>,
    pub explicit: bool,
    pub orphan: bool,
}

impl Pkg {
    pub fn foreign(&self) -> bool {
        &*self.repo == FOREIGN
    }
}

#[derive(Default)]
pub struct Snapshot {
    pub sync: Vec<Pkg>,
    pub local: Vec<Pkg>,
}

#[derive(Clone, Debug)]
pub struct Update {
    pub name: String,
    pub old: String,
    pub new: String,
    pub repo: String,
    pub size: i64,
    pub ignored: bool,
}

#[derive(Default)]
pub struct Updates {
    pub list: Vec<Update>,
    pub errors: Vec<String>,
}

/// What a detail pane describes.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Key {
    Local(String),
    Sync(String, String),
    Aur(String),
}

pub type Rows = Vec<(&'static str, String)>;

pub enum Req {
    Reload,
    Detail(Key),
}

#[derive(Default, Debug)]
struct Conf {
    root: String,
    dbpath: String,
    gpgdir: String,
    arch: Vec<String>,
    ignore_pkg: Vec<String>,
    ignore_group: Vec<String>,
    parallel: u32,
    repos: Vec<(String, Vec<String>)>,
}

impl Conf {
    /// `pacman-conf` resolves Include directives and defaults for us.
    fn load() -> Res<Conf> {
        let out = Command::new("pacman-conf")
            .output()
            .map_err(|e| tf!("pacman-conf を実行できません: {e}", "Cannot run pacman-conf: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(Self::parse(&String::from_utf8_lossy(&out.stdout)))
    }

    fn parse(text: &str) -> Conf {
        let mut c = Conf { parallel: 1, ..Conf::default() };
        for line in text.lines() {
            if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                if s != "options" {
                    c.repos.push((s.into(), Vec::new()));
                }
                continue;
            }
            let Some((k, v)) = line.split_once(" = ") else { continue };
            match (k, c.repos.last_mut()) {
                ("Server", Some((_, servers))) => servers.push(v.into()),
                (_, Some(_)) => {}
                ("RootDir", _) => c.root = v.into(),
                ("DBPath", _) => c.dbpath = v.into(),
                ("GPGDir", _) => c.gpgdir = v.into(),
                ("Architecture", _) => c.arch.push(v.into()),
                ("IgnorePkg", _) => c.ignore_pkg.push(v.into()),
                ("IgnoreGroup", _) => c.ignore_group.push(v.into()),
                ("ParallelDownloads", _) => c.parallel = v.parse().unwrap_or(1),
                _ => {}
            }
        }
        c
    }

    fn open(&self, dbpath: &str) -> Res<Alpm> {
        Alpm::new(self.root.as_str(), dbpath).map_err(|e| format!("libalpm: {e}"))
    }
}

/// What the worker keeps to answer detail requests.
struct State {
    alpm: Alpm,
    /// (repo, text) as loaded by `syncdb`.
    sync: Vec<(Arc<str>, String)>,
}

impl State {
    fn load() -> Res<State> {
        let conf = Conf::load()?;
        // A fresh handle is the only way to see on-disk changes.
        let alpm = conf.open(&conf.dbpath)?;
        let dir = Path::new(&conf.dbpath).join("sync");
        let cache = cache_dir().ok();
        let sync = std::thread::scope(|s| {
            let jobs: Vec<_> = conf
                .repos
                .iter()
                .map(|(repo, _)| {
                    let (db, cache) = (dir.join(format!("{repo}.db")), cache.as_deref());
                    s.spawn(move || syncdb::load(&db, cache))
                })
                .collect();
            // libalpm reads the local database lazily; do it meanwhile.
            alpm.localdb().pkgs().iter().for_each(|p| _ = p.desc());
            conf.repos
                .iter()
                .zip(jobs)
                .map(|((repo, _), j)| {
                    let text = j.join().unwrap_or_else(|_| Err(tf!("{repo}: 内部エラー", "{repo}: internal error")))?;
                    Ok((repo.as_str().into(), text))
                })
                .collect::<Res<Vec<_>>>()
        })?;
        Ok(State { alpm, sync })
    }
}

pub fn worker(rx: Receiver<Req>, tx: Sender<Msg>) {
    let mut state: Option<State> = None;
    for req in rx {
        let msg = match req {
            Req::Reload => {
                state = None;
                let snap = State::load().map(|s| snapshot(state.insert(s)));
                trim();
                Msg::Loaded(snap)
            }
            Req::Detail(key) => {
                let rows = state.as_ref().and_then(|s| detail(s, &key)).unwrap_or_default();
                Msg::Detail(key, rows)
            }
        };
        if tx.send(msg).is_err() {
            return;
        }
    }
}

/// Return memory freed after a bulk load to the system.
fn trim() {
    // SAFETY: no preconditions.
    unsafe { libc::malloc_trim(0) };
}

fn pkg(name: &str, ver: &str, desc: &str, isize: i64, repo: Arc<str>) -> Pkg {
    let mut hay = String::with_capacity(name.len() + desc.len() + 1);
    hay.extend([name, "\n", desc]);
    if hay.is_ascii() {
        hay.make_ascii_lowercase();
    } else {
        hay = hay.to_lowercase();
    }
    Pkg {
        name: name.into(),
        ver: ver.into(),
        desc: desc.into(),
        hay,
        repo,
        isize,
        installed: None,
        explicit: false,
        orphan: false,
    }
}

fn snapshot(state: &State) -> Snapshot {
    let locals = state.alpm.localdb().pkgs();
    let mut installed: HashMap<&str, (&Package, Option<Arc<str>>)> =
        locals.iter().map(|p| (p.name(), (p, None))).collect();

    let mut sync = Vec::new();
    for (repo, text) in &state.sync {
        for e in syncdb::entries(text) {
            let (mut name, mut ver, mut desc, mut isize) = ("", "", "", 0);
            for (k, v) in e.sections() {
                match k {
                    "NAME" => name = v,
                    "VERSION" => ver = v,
                    "DESC" => desc = v,
                    "ISIZE" => isize = v.parse().unwrap_or(0),
                    _ => {}
                }
            }
            let mut pkg = pkg(name, ver, desc, isize, repo.clone());
            if let Some((l, r)) = installed.get_mut(name) {
                pkg.installed = Some(l.version().to_string());
                r.get_or_insert_with(|| repo.clone());
            }
            sync.push(pkg);
        }
    }

    let needed = needed(locals);
    let foreign: Arc<str> = FOREIGN.into();
    let local = locals
        .iter()
        .map(|p| {
            let repo = installed[p.name()].1.clone().unwrap_or_else(|| foreign.clone());
            let mut pkg = pkg(p.name(), p.version(), p.desc().unwrap_or(""), p.isize(), repo);
            pkg.explicit = p.reason() == PackageReason::Explicit;
            pkg.orphan = !pkg.explicit && !needed.contains(p.name());
            pkg
        })
        .collect();
    Snapshot { sync, local }
}

/// Names of installed packages some other installed package (optionally) depends on.
/// One pass over all dependencies; asking libalpm per package is quadratic.
/// Version constraints are ignored, which can only under-report orphans.
fn needed<'a>(locals: AlpmList<'a, &'a Package>) -> HashSet<&'a str> {
    let mut providers: HashMap<&str, Vec<&str>> = HashMap::new();
    for p in locals {
        providers.entry(p.name()).or_default().push(p.name());
        for v in p.provides() {
            providers.entry(v.name()).or_default().push(p.name());
        }
    }
    let mut needed = HashSet::new();
    for p in locals {
        for d in p.depends().iter().chain(p.optdepends()) {
            for &n in providers.get(d.name()).into_iter().flatten() {
                if n != p.name() {
                    needed.insert(n);
                }
            }
        }
    }
    needed
}

fn deps(l: AlpmList<&Dep>) -> String {
    l.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("  ")
}

fn strs(l: AlpmList<&str>) -> String {
    l.iter().collect::<Vec<_>>().join("  ")
}

fn detail(state: &State, key: &Key) -> Option<Rows> {
    let mut rows = match key {
        Key::Local(name) => local_detail(state.alpm.localdb().pkg(name.as_str()).ok()?),
        Key::Sync(repo, name) => {
            let (_, text) = state.sync.iter().find(|(r, _)| **r == **repo)?;
            sync_detail(syncdb::find(text, name)?)
        }
        Key::Aur(_) => return None,
    };
    rows.retain(|(_, v)| !v.is_empty());
    Some(rows)
}

fn local_detail(p: &Package) -> Rows {
    let reason = match p.reason() {
        PackageReason::Explicit => t("明示的", "explicit"),
        _ => t("依存関係として", "as a dependency"),
    };
    vec![
        ("URL", p.url().unwrap_or("").into()),
        (t("ライセンス", "Licenses"), strs(p.licenses())),
        (t("グループ", "Groups"), strs(p.groups())),
        (t("サイズ", "Size"), human(p.isize())),
        (t("導入理由", "Reason"), reason.into()),
        (t("導入日", "Installed on"), date(p.install_date().unwrap_or(0))),
        (t("必要とする", "Required by"), p.required_by().iter().collect::<Vec<_>>().join("  ")),
        (t("任意で使用", "Optional for"), p.optional_for().iter().collect::<Vec<_>>().join("  ")),
        (t("ビルド日", "Built on"), date(p.build_date())),
        (t("作成者", "Packager"), p.packager().unwrap_or("").into()),
        (t("依存", "Depends"), deps(p.depends())),
        (t("任意依存", "Optional deps"), p.optdepends().iter().map(|d| d.to_string()).collect::<Vec<_>>().join("\n")),
        (t("提供", "Provides"), deps(p.provides())),
        (t("競合", "Conflicts"), deps(p.conflicts())),
        (t("置換", "Replaces"), deps(p.replaces())),
    ]
}

fn sync_detail(e: syncdb::Entry) -> Rows {
    let num = |k| e.get(k).parse::<i64>().unwrap_or(0);
    let list = |k| e.get(k).replace('\n', "  ");
    vec![
        ("URL", list("URL")),
        (t("ライセンス", "Licenses"), list("LICENSE")),
        (t("グループ", "Groups"), list("GROUPS")),
        (t("サイズ", "Size"), human(num("ISIZE"))),
        (t("DLサイズ", "Download"), human(num("CSIZE"))),
        (t("ビルド日", "Built on"), date(num("BUILDDATE"))),
        (t("作成者", "Packager"), list("PACKAGER")),
        (t("依存", "Depends"), list("DEPENDS")),
        (t("任意依存", "Optional deps"), e.get("OPTDEPENDS").into()),
        (t("提供", "Provides"), list("PROVIDES")),
        (t("競合", "Conflicts"), list("CONFLICTS")),
        (t("置換", "Replaces"), list("REPLACES")),
    ]
}

/// Check repos and the AUR in parallel. `foreign` is (name, version).
pub fn check_updates(foreign: Vec<(String, String)>) -> Updates {
    let (repo, aur) = std::thread::scope(|s| {
        let aur = s.spawn(|| aur::updates(&foreign));
        (repo_updates(), aur.join().unwrap_or_else(|_| Err(t("AUR: 内部エラー", "AUR: internal error").into())))
    });
    let mut u = Updates::default();
    match repo {
        Ok(r) => u = r,
        Err(e) => u.errors.push(e),
    }
    match aur {
        Ok(mut l) => {
            let conf = Conf::load().unwrap_or_default();
            l.iter_mut().for_each(|p| p.ignored = conf.ignore_pkg.contains(&p.name));
            u.list.extend(l);
        }
        Err(e) => u.errors.push(e),
    }
    trim();
    u
}

fn cache_dir() -> Res<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cache")))
        .ok_or(t("HOME が未設定です", "HOME is not set"))?;
    Ok(base.join("pkg-tui"))
}

/// Like checkupdates(8): refresh a private copy of the sync databases, so no
/// root is needed and the system is never left in a partial-upgrade state.
fn repo_updates() -> Res<Updates> {
    let conf = Conf::load()?;
    let dir = cache_dir()?;
    let io = |e: std::io::Error| format!("{}: {e}", dir.display());
    let db = dir.join("db");
    fs::create_dir_all(db.join("sync")).map_err(io)?;

    let lock = File::create(dir.join("check.lock")).map_err(io)?;
    lock.lock().map_err(io)?;
    // We hold our own lock, so a leftover libalpm lock is from a killed run.
    let _ = fs::remove_file(db.join("db.lck"));

    let link = db.join("local");
    let target = Path::new(&conf.dbpath).join("local");
    if fs::read_link(&link).ok().as_ref() != Some(&target) {
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(&target, &link).map_err(io)?;
    }
    for (repo, _) in &conf.repos {
        seed(&Path::new(&conf.dbpath).join("sync"), &db.join("sync"), repo);
    }

    let mut h = conf.open(&db.to_string_lossy())?;
    let e = |e: alpm::Error| format!("libalpm: {e}");
    h.set_gpgdir(conf.gpgdir.as_str()).map_err(e)?;
    h.set_architectures(conf.arch.iter().map(|s| s.as_str())).map_err(e)?;
    h.set_ignorepkgs(conf.ignore_pkg.iter().map(|s| s.as_str())).map_err(e)?;
    h.set_ignoregroups(conf.ignore_group.iter().map(|s| s.as_str())).map_err(e)?;
    h.set_parallel_downloads(conf.parallel);
    for (repo, _) in &conf.repos {
        // Read for display only. Installing goes through pacman, which applies
        // the configured signature policy.
        h.register_syncdb(repo.as_str(), SigLevel::NONE).map_err(e)?;
    }
    for (d, (_, servers)) in h.syncdbs_mut().iter().zip(&conf.repos) {
        for s in servers {
            d.add_server(s.as_str()).map_err(e)?;
        }
    }

    let mut out = Updates::default();
    if let Err(e) = h.syncdbs_mut().update(false) {
        out.errors.push(tf!(
            "DB 同期失敗 (前回のデータで表示): {e}",
            "Database sync failed (showing earlier data): {e}"
        ));
    }
    for l in h.localdb().pkgs() {
        if let Some(n) = l.sync_new_version(h.syncdbs()) {
            out.list.push(Update {
                name: n.name().into(),
                old: l.version().to_string(),
                new: n.version().to_string(),
                repo: n.db().map_or("", |d| d.name()).into(),
                size: n.size(),
                ignored: l.should_ignore() || n.should_ignore(),
            });
        }
    }
    Ok(out)
}

/// Copy the system database if it is newer than ours. Keeping its mtime lets
/// libalpm skip the download when the mirror has nothing newer.
fn seed(from: &Path, to: &Path, repo: &str) {
    let file = format!("{repo}.db");
    let (src, dst) = (from.join(&file), to.join(&file));
    let mtime = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(sys) = mtime(&src) else { return };
    if mtime(&dst).is_some_and(|own| own >= sys) {
        return;
    }
    // Best effort: on failure libalpm downloads the whole file.
    let tmp = to.join(format!("{repo}.seed"));
    let _ = fs::copy(&src, &tmp)
        .and_then(|_| File::options().write(true).open(&tmp)?.set_modified(sys))
        .and_then(|_| fs::rename(&tmp, &dst));
}

pub fn human(n: i64) -> String {
    let mut v = n as f64;
    for unit in ["B", "KiB", "MiB"] {
        if v < 1024.0 {
            return if unit == "B" { format!("{n} B") } else { format!("{v:.1} {unit}") };
        }
        v /= 1024.0;
    }
    format!("{v:.2} GiB")
}

pub fn date(t: i64) -> String {
    if t <= 0 {
        return String::new();
    }
    let t = t as libc::time_t;
    // SAFETY: both pointers are valid for the call; tm is plain data.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return String::new();
        }
        tm
    };
    format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pacman_conf_output() {
        let c = Conf::parse(
            "[options]\nRootDir = /\nDBPath = /db/\nIgnorePkg = a\nIgnorePkg = b\n\
             ParallelDownloads = 5\n[core]\nUsage = All\nServer = https://x/core\n\
             Server = https://y/core\n[extra]\nServer = https://x/extra\n",
        );
        assert_eq!((c.root.as_str(), c.dbpath.as_str(), c.parallel), ("/", "/db/", 5));
        assert_eq!(c.ignore_pkg, ["a", "b"]);
        assert_eq!(c.repos.len(), 2);
        assert_eq!(c.repos[0].1.len(), 2);
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(1536), "1.5 KiB");
        assert_eq!(human(3 << 30), "3.00 GiB");
    }
}
