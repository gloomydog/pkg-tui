//! Application state and key handling. No I/O happens here: work is sent to
//! the worker threads and their answers come back through `handle`.

use crate::{
    Msg,
    aur::{AurPkg, Job},
    code::File,
    helper::{Cmd, Helper},
    lang::t,
    pac::{self, Key, Pkg, Req, Rows, Snapshot, Update, Updates},
    tf,
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    cmp::Reverse,
    collections::{BTreeSet, HashMap},
    sync::mpsc::Sender,
    time::{Duration, Instant},
};

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);
const INFO_DEBOUNCE: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Search,
    Installed,
    Updates,
}

pub const TABS: [Tab; 3] = [Tab::Search, Tab::Installed, Tab::Updates];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Filter {
    All,
    Explicit,
    Foreign,
    Orphan,
}

/// Index into the collection that owns the data.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Row {
    Sync(usize),
    Aur(usize),
    Local(usize),
    Update(usize),
}

#[derive(Default)]
pub struct View {
    pub query: String,
    pub rows: Vec<Row>,
    pub sel: usize,
    pub offset: usize,
    /// Marked packages as (repo, name).
    pub marks: BTreeSet<(String, String)>,
}

pub struct Preview {
    pub name: String,
    /// PKGBUILD first, then install scripts, then the rest. Never empty.
    pub files: Option<Result<Vec<File>, String>>,
    pub cur: usize,
}

impl Preview {
    pub fn file(&self) -> Option<&File> {
        self.files.as_ref()?.as_ref().ok()?.get(self.cur)
    }
}

pub enum Action {
    Quit,
    Language,
    Run(Vec<Cmd>),
}

pub struct Senders {
    pub pac: Sender<Req>,
    pub search: Sender<Job>,
    pub fetch: Sender<Job>,
    pub updates: Sender<Vec<(String, String)>>,
}

pub struct App {
    pub tab: Tab,
    pub views: [View; 3],
    pub typing: bool,
    pub help: bool,
    pub filter: Filter,
    pub by_size: bool,
    pub snap: Snapshot,
    pub loaded: bool,
    pub aur: Vec<AurPkg>,
    pub updates: Option<Updates>,
    pub checking: bool,
    pub searching: bool,
    /// `None` marks a request in flight.
    pub details: HashMap<Key, Option<Rows>>,
    pub detail_scroll: u16,
    pub preview: Option<Preview>,
    pub status: String,
    pub helper: Helper,
    /// List height of the last frame, for paging.
    pub page: usize,
    /// Outstanding worker replies.
    pub pending: usize,
    local_idx: HashMap<String, usize>,
    aur_term: String,
    search_at: Option<Instant>,
    info_at: Option<Instant>,
    tx: Senders,
}

impl App {
    pub fn new(tx: Senders, helper: Helper) -> Self {
        let mut app = App {
            tab: Tab::Search,
            views: Default::default(),
            typing: true,
            help: false,
            filter: Filter::All,
            by_size: false,
            snap: Snapshot::default(),
            loaded: false,
            aur: Vec::new(),
            updates: None,
            checking: false,
            searching: false,
            details: HashMap::new(),
            detail_scroll: 0,
            preview: None,
            status: String::new(),
            helper,
            page: 10,
            pending: 0,
            local_idx: HashMap::new(),
            aur_term: String::new(),
            search_at: None,
            info_at: None,
            tx,
        };
        app.reload();
        app
    }

    pub fn reload(&mut self) {
        self.pending += 1;
        let _ = self.tx.pac.send(Req::Reload);
    }

    pub fn view(&self) -> &View {
        &self.views[self.tab as usize]
    }

    fn view_mut(&mut self) -> &mut View {
        &mut self.views[self.tab as usize]
    }

    pub fn update_list(&self) -> &[Update] {
        self.updates.as_ref().map_or(&[], |u| &u.list)
    }

    pub fn installed(&self, name: &str) -> Option<&Pkg> {
        self.local_idx.get(name).map(|&i| &self.snap.local[i])
    }

    /// (repo, name) of a row.
    pub fn ident(&self, row: Row) -> (&str, &str) {
        match row {
            Row::Sync(i) => (&self.snap.sync[i].repo, &self.snap.sync[i].name),
            Row::Local(i) => (&self.snap.local[i].repo, &self.snap.local[i].name),
            Row::Aur(i) => ("aur", &self.aur[i].name),
            Row::Update(i) => (&self.update_list()[i].repo, &self.update_list()[i].name),
        }
    }

    fn owned_ident(&self, row: Row) -> (String, String) {
        let (r, n) = self.ident(row);
        (r.into(), n.into())
    }

    pub fn current(&self) -> Option<Row> {
        self.view().rows.get(self.view().sel).copied()
    }

    pub fn current_key(&self) -> Option<Key> {
        let row = self.current()?;
        let (repo, name) = self.owned_ident(row);
        Some(match row {
            Row::Local(_) => Key::Local(name),
            _ if repo == "aur" => Key::Aur(name),
            // The new version is only in the private database of the check.
            Row::Update(_) => Key::Local(name),
            _ => Key::Sync(repo, name),
        })
    }

    // ---- timers ----------------------------------------------------------

    pub fn deadline(&self) -> Option<Instant> {
        self.search_at.into_iter().chain(self.info_at).min()
    }

    /// Fire expired timers. Returns whether anything visible changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if self.search_at.is_some_and(|t| t <= now) {
            self.search_at = None;
            if let Some(term) = aur_term(&self.views[Tab::Search as usize].query)
                && term != self.aur_term
            {
                self.aur_term = term.clone();
                self.searching = true;
                self.pending += 1;
                let _ = self.tx.search.send(Job::Search(term));
                changed = true;
            }
        }
        if self.info_at.is_some_and(|t| t <= now) {
            self.info_at = None;
            if let Some(Key::Aur(name)) = self.current_key()
                && !self.details.contains_key(&Key::Aur(name.clone()))
            {
                self.details.insert(Key::Aur(name.clone()), None);
                self.pending += 1;
                let _ = self.tx.fetch.send(Job::Info(name));
            }
        }
        changed
    }

    // ---- worker replies --------------------------------------------------

    pub fn handle(&mut self, msg: Msg) {
        self.pending = self.pending.saturating_sub(1);
        match msg {
            Msg::Skipped => {}
            Msg::Loaded(Ok(snap)) => {
                let keep = self.selections();
                self.snap = snap;
                self.loaded = true;
                self.local_idx =
                    self.snap.local.iter().enumerate().map(|(i, p)| (p.name.clone(), i)).collect();
                self.details.clear();
                self.prune_updates();
                self.rebuild_all(keep);
            }
            Msg::Loaded(Err(e)) => self.status = e,
            Msg::Detail(key, rows) => {
                self.details.insert(key, Some(rows));
            }
            Msg::AurSearch(res, term) => {
                if term != self.aur_term {
                    return; // superseded while in flight
                }
                self.searching = false;
                let keep = self.selections();
                match res {
                    Ok(list) => {
                        self.aur = list;
                        if self.status.starts_with("AUR") {
                            self.status.clear();
                        }
                    }
                    Err(e) => {
                        self.aur.clear();
                        self.status = e;
                        self.aur_term.clear(); // allow a retry
                    }
                }
                self.rebuild_all(keep);
            }
            Msg::AurInfo(res, name) => {
                let rows = match res {
                    Ok(Some(p)) => aur_rows(&p),
                    Ok(None) => vec![(t("情報", "Info"), t("AUR に見つかりません", "Not found in the AUR").into())],
                    Err(e) => vec![(t("エラー", "Error"), e)],
                };
                self.details.insert(Key::Aur(name), Some(rows));
            }
            Msg::Files(res, name) => {
                if let Some(p) = self.preview.as_mut().filter(|p| p.name == name) {
                    p.files = Some(res);
                }
            }
            Msg::Updates(u) => {
                let keep = self.selections();
                self.checking = false;
                self.status = u.errors.join(" / ");
                self.updates = Some(u);
                self.prune_updates();
                self.rebuild_all(keep);
            }
        }
        self.want_detail();
    }

    /// Drop updates that have been installed since the check.
    fn prune_updates(&mut self) {
        let Some(mut u) = self.updates.take() else { return };
        if self.loaded {
            u.list.retain_mut(|p| match self.installed(&p.name) {
                Some(l) if alpm::vercmp(p.new.as_str(), l.ver.as_str()).is_gt() => {
                    p.old.clone_from(&l.ver);
                    true
                }
                _ => false,
            });
        }
        self.updates = Some(u);
    }

    // ---- lists -----------------------------------------------------------

    /// The selected package of each view, to restore it after its list changed.
    fn selections(&self) -> [Option<(String, String)>; 3] {
        TABS.map(|t| {
            let v = &self.views[t as usize];
            // While typing, the best match should stay selected.
            if t == Tab::Search && self.typing && v.sel == 0 {
                return None;
            }
            v.rows.get(v.sel).map(|&r| self.owned_ident(r))
        })
    }

    fn rebuild_all(&mut self, keep: [Option<(String, String)>; 3]) {
        for (t, k) in TABS.into_iter().zip(keep) {
            self.rebuild(t, k);
        }
    }

    fn rebuild(&mut self, tab: Tab, keep: Option<(String, String)>) {
        let query = self.views[tab as usize].query.to_lowercase();
        let rows = match tab {
            Tab::Search => self.search_rows(&query),
            Tab::Installed => self.local_rows(&query),
            Tab::Updates => (0..self.update_list().len())
                .filter(|&i| matches(&self.update_list()[i].name, &query))
                .map(Row::Update)
                .collect(),
        };
        let sel = keep
            .and_then(|(repo, name)| rows.iter().position(|&r| self.ident(r) == (&repo, &name)));
        let v = &mut self.views[tab as usize];
        v.sel = sel.unwrap_or(if v.sel < rows.len() && !rows.is_empty() && !self.typing {
            v.sel
        } else {
            0
        });
        v.rows = rows;
    }

    fn search_rows(&self, query: &str) -> Vec<Row> {
        let sync = &self.snap.sync;
        let Some(first) = query.split_whitespace().next() else {
            return (0..sync.len()).map(Row::Sync).collect();
        };
        // Match quality, repos before AUR, popularity, name.
        type Order<'a> = (u8, bool, Reverse<u64>, &'a str);
        let mut hits: Vec<(Order, Row)> = Vec::new();
        for (i, p) in sync.iter().enumerate() {
            if matches(&p.hay, query) {
                hits.push(((rank(&p.name, first), false, Reverse(0), &p.name), Row::Sync(i)));
            }
        }
        for (i, p) in self.aur.iter().enumerate() {
            let hay = format!("{}\n{}", p.name, p.description.as_deref().unwrap_or(""));
            if matches(&hay.to_lowercase(), query) {
                let pop = Reverse((p.popularity * 1e6) as u64);
                hits.push(((rank(&p.name, first), true, pop, &p.name), Row::Aur(i)));
            }
        }
        hits.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        hits.into_iter().map(|(_, r)| r).collect()
    }

    fn local_rows(&self, query: &str) -> Vec<Row> {
        let local = &self.snap.local;
        let mut rows: Vec<usize> = (0..local.len())
            .filter(|&i| {
                let p = &local[i];
                let shown = match self.filter {
                    Filter::All => true,
                    Filter::Explicit => p.explicit,
                    Filter::Foreign => p.foreign(),
                    Filter::Orphan => p.orphan,
                };
                shown && matches(&p.hay, query)
            })
            .collect();
        let first = query.split_whitespace().next();
        rows.sort_by(|&a, &b| {
            let (a, b) = (&local[a], &local[b]);
            if self.by_size {
                return b.isize.cmp(&a.isize);
            }
            let key = |p: &Pkg| first.map_or(0, |f| rank(&p.name, f));
            key(a).cmp(&key(b)).then_with(|| a.name.cmp(&b.name))
        });
        rows.into_iter().map(Row::Local).collect()
    }

    fn query_changed(&mut self) {
        self.view_mut().sel = 0;
        self.rebuild(self.tab, None);
        if self.tab == Tab::Search {
            self.search_at = Some(Instant::now() + SEARCH_DEBOUNCE);
        }
        self.moved();
    }

    fn select(&mut self, to: usize) {
        let last = self.view().rows.len().saturating_sub(1);
        self.view_mut().sel = to.min(last);
        self.moved();
    }

    fn moved(&mut self) {
        self.detail_scroll = 0;
        self.want_detail();
    }

    fn want_detail(&mut self) {
        self.info_at = None;
        let Some(key) = self.current_key() else { return };
        if self.details.contains_key(&key) {
            return;
        }
        if let Key::Aur(_) = key {
            self.info_at = Some(Instant::now() + INFO_DEBOUNCE);
        } else {
            self.details.insert(key.clone(), None);
            self.pending += 1;
            let _ = self.tx.pac.send(Req::Detail(key));
        }
    }

    fn open_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.typing = false;
        if tab == Tab::Updates && self.updates.is_none() {
            self.check();
        }
        self.moved();
    }

    fn check(&mut self) {
        if self.checking {
            return;
        }
        if !self.loaded {
            self.status = t("データベースを読み込み中です", "Still loading the databases").into();
            return;
        }
        let foreign = self.snap.local.iter().filter(|p| p.foreign());
        let foreign = foreign.map(|p| (p.name.clone(), p.ver.clone())).collect();
        self.checking = true;
        self.status.clear();
        self.pending += 1;
        let _ = self.tx.updates.send(foreign);
    }

    // ---- keys ------------------------------------------------------------

    pub fn key(&mut self, k: KeyEvent) -> Option<Action> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            return Some(Action::Quit);
        }
        if self.help {
            self.help = false;
            return None;
        }
        if self.preview.is_some() {
            return self.preview_key(k, ctrl);
        }
        if self.typing && self.typing_key(k, ctrl) {
            return None;
        }
        let (sel, page) = (self.view().sel, self.page.max(1));
        match k.code {
            KeyCode::Char('d') if ctrl => self.select(sel + page / 2),
            KeyCode::Char('u') if ctrl => self.select(sel.saturating_sub(page / 2)),
            _ if ctrl => {}
            KeyCode::Down | KeyCode::Char('j') => self.select(sel + 1),
            KeyCode::Up | KeyCode::Char('k') => self.select(sel.saturating_sub(1)),
            KeyCode::PageDown => self.select(sel + page),
            KeyCode::PageUp => self.select(sel.saturating_sub(page)),
            KeyCode::Home | KeyCode::Char('g') => self.select(0),
            KeyCode::End | KeyCode::Char('G') => self.select(usize::MAX),
            KeyCode::Char('J') => self.detail_scroll = self.detail_scroll.saturating_add(1),
            KeyCode::Char('K') => self.detail_scroll = self.detail_scroll.saturating_sub(1),
            KeyCode::Char('q') => return Some(Action::Quit),
            KeyCode::Char('L') => return Some(Action::Language),
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('/') => self.typing = true,
            KeyCode::Esc => {
                self.status.clear();
                self.view_mut().marks.clear();
            }
            KeyCode::Char('1') => self.open_tab(Tab::Search),
            KeyCode::Char('2') => self.open_tab(Tab::Installed),
            KeyCode::Char('3') => self.open_tab(Tab::Updates),
            KeyCode::Tab => self.open_tab(TABS[(self.tab as usize + 1) % 3]),
            KeyCode::BackTab => self.open_tab(TABS[(self.tab as usize + 2) % 3]),
            KeyCode::Char(' ') => {
                if let Some(row) = self.current() {
                    let id = self.owned_ident(row);
                    let marks = &mut self.view_mut().marks;
                    if !marks.remove(&id) {
                        marks.insert(id);
                    }
                    self.select(sel + 1);
                }
            }
            KeyCode::Char('f') if self.tab == Tab::Installed => {
                self.filter = match self.filter {
                    Filter::All => Filter::Explicit,
                    Filter::Explicit => Filter::Foreign,
                    Filter::Foreign => Filter::Orphan,
                    Filter::Orphan => Filter::All,
                };
                self.relist();
            }
            KeyCode::Char('s') if self.tab == Tab::Installed => {
                self.by_size = !self.by_size;
                self.relist();
            }
            KeyCode::Char('R') => self.check(),
            KeyCode::Char('p') | KeyCode::Enter => self.open_preview(k.code == KeyCode::Enter),
            KeyCode::Char('i') => return self.install(),
            KeyCode::Char('x') => return self.remove(),
            KeyCode::Char('u') => return Some(Action::Run(vec![self.helper.upgrade()])),
            _ => {}
        }
        None
    }

    fn relist(&mut self) {
        self.view_mut().sel = 0;
        self.rebuild(self.tab, None);
        self.moved();
    }

    /// Returns false for keys that should act on the list instead.
    fn typing_key(&mut self, k: KeyEvent, ctrl: bool) -> bool {
        let q = &mut self.views[self.tab as usize].query;
        match k.code {
            KeyCode::Enter | KeyCode::Esc => {
                self.typing = false;
                return true;
            }
            KeyCode::Backspace => {
                q.pop();
            }
            KeyCode::Char('u') if ctrl => q.clear(),
            KeyCode::Char('w') if ctrl => {
                let t = q.trim_end();
                q.truncate(t.rfind(' ').map_or(0, |i| i + 1));
            }
            KeyCode::Char(c) if !ctrl => q.push(c),
            _ => return false,
        }
        self.query_changed();
        true
    }

    fn preview_key(&mut self, k: KeyEvent, ctrl: bool) -> Option<Action> {
        let page = self.page.max(1);
        let p = self.preview.as_mut()?;
        let count = p.files.as_ref().and_then(|f| f.as_ref().ok()).map_or(1, |f| f.len());
        let last = p.file().map_or(0, |f| f.lines.len().saturating_sub(1));
        let scroll = p.file().map_or(0, |f| f.scroll);
        let to = match k.code {
            KeyCode::Char('d') if ctrl => scroll + page / 2,
            KeyCode::Char('u') if ctrl => scroll.saturating_sub(page / 2),
            KeyCode::Down | KeyCode::Char('j') => scroll + 1,
            KeyCode::Up | KeyCode::Char('k') => scroll.saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char(' ') => scroll + page,
            KeyCode::PageUp => scroll.saturating_sub(page),
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => last,
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                p.cur = (p.cur + 1) % count;
                return None;
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                p.cur = (p.cur + count - 1) % count;
                return None;
            }
            KeyCode::Esc | KeyCode::Char('q' | 'p') | KeyCode::Enter => {
                self.preview = None;
                return None;
            }
            KeyCode::Char('i') => {
                let name = p.name.clone();
                return self.install_targets([("aur".into(), name)].into());
            }
            _ => return None,
        };
        if let Some(Ok(files)) = &mut p.files {
            files[p.cur].scroll = to.min(last);
        }
        None
    }

    fn open_preview(&mut self, quiet: bool) {
        let Some(row) = self.current() else { return };
        let (repo, name) = self.owned_ident(row);
        if repo != "aur" && repo != pac::FOREIGN {
            if !quiet {
                self.status = tf!(
                    "{name} は公式リポジトリのパッケージです (プレビューは AUR のみ)",
                    "{name} is a repo package (preview is AUR only)"
                );
            }
            return;
        }
        let base = match row {
            Row::Aur(i) => Some(self.aur[i].package_base.clone()),
            _ => None,
        };
        self.pending += 1;
        let _ = self.tx.fetch.send(Job::Files { name: name.clone(), base });
        self.preview = Some(Preview { name, files: None, cur: 0 });
    }

    /// Marked packages, or the selected one.
    fn targets(&self) -> BTreeSet<(String, String)> {
        let marks = &self.view().marks;
        if marks.is_empty() {
            self.current().map(|r| self.owned_ident(r)).into_iter().collect()
        } else {
            marks.clone()
        }
    }

    fn install(&mut self) -> Option<Action> {
        let targets = self.targets();
        if self.tab == Tab::Updates && targets.iter().any(|(r, _)| r != "aur") {
            self.status = t(
                "公式パッケージの個別更新は部分アップグレードになるため非対応です。u で全体を更新してください",
                "Updating single repo packages is an unsupported partial upgrade. Press u to upgrade everything",
            )
            .into();
            return None;
        }
        self.install_targets(targets)
    }

    fn install_targets(&mut self, targets: BTreeSet<(String, String)>) -> Option<Action> {
        let cmd = self.helper.install(&targets);
        self.run(cmd)
    }

    fn remove(&mut self) -> Option<Action> {
        let mut names: Vec<_> = self.targets().into_iter().map(|(_, n)| n).collect();
        names.retain(|n| self.installed(n).is_some());
        names.dedup();
        if names.is_empty() {
            self.status = t("インストールされていません", "Not installed").into();
            return None;
        }
        let cmd = self.helper.remove(&names);
        self.run(cmd)
    }

    fn run(&mut self, cmd: Result<Vec<Cmd>, String>) -> Option<Action> {
        match cmd {
            Ok(c) => Some(Action::Run(c)),
            Err(e) => {
                self.status = e;
                None
            }
        }
    }

    /// Detail labels are stored translated, so fetch them again.
    pub fn language_changed(&mut self) {
        self.status.clear();
        self.details.clear();
        self.want_detail();
    }

    /// Called after an external command ran.
    pub fn finished(&mut self, ok: bool, status: String) {
        if ok {
            self.view_mut().marks.clear();
            self.preview = None;
        }
        self.status = status;
        self.reload();
    }
}

fn matches(hay: &str, query: &str) -> bool {
    query.split_whitespace().all(|t| hay.contains(t))
}

fn rank(name: &str, term: &str) -> u8 {
    match name.find(term) {
        Some(0) if name.len() == term.len() => 0,
        Some(0) => 1,
        Some(_) => 2,
        None => 3,
    }
}

/// The RPC takes a single term; use the most selective one and filter locally.
fn aur_term(query: &str) -> Option<String> {
    let t = query.split_whitespace().max_by_key(|t| t.len())?;
    (t.len() >= 2).then(|| t.to_lowercase())
}

fn aur_rows(p: &AurPkg) -> Rows {
    let j = |v: &[String]| v.join("  ");
    let mut rows: Rows = vec![
        ("URL", p.url.clone().unwrap_or_default()),
        ("AUR", format!("https://aur.archlinux.org/packages/{}", p.name)),
        (t("ベース", "Base"), if p.package_base == p.name { String::new() } else { p.package_base.clone() }),
        (t("ライセンス", "Licenses"), j(&p.license)),
        (t("メンテナ", "Maintainer"), p.maintainer.clone().unwrap_or_else(|| t("なし (孤児)", "none (orphaned)").into())),
        (t("投票/人気", "Votes/Popularity"), format!("{} / {:.2}", p.num_votes, p.popularity)),
        (t("最終更新", "Last updated"), pac::date(p.last_modified)),
        (t("期限切れ", "Out of date"), p.out_of_date.map(pac::date).unwrap_or_default()),
        (t("依存", "Depends"), j(&p.depends)),
        (t("ビルド依存", "Make deps"), j(&p.make_depends)),
        (t("任意依存", "Optional deps"), p.opt_depends.join("\n")),
        (t("提供", "Provides"), j(&p.provides)),
        (t("競合", "Conflicts"), j(&p.conflicts)),
    ];
    rows.retain(|(_, v)| !v.is_empty());
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};

    fn pkg(repo: &str, name: &str, ver: &str, desc: &str) -> Pkg {
        Pkg {
            name: name.into(),
            ver: ver.into(),
            desc: desc.into(),
            hay: format!("{name}\n{desc}").to_lowercase(),
            repo: repo.into(),
            isize: 0,
            installed: None,
            explicit: true,
            orphan: false,
        }
    }

    fn app() -> (App, Receiver<Job>) {
        let (pac, _) = channel();
        let (search, rx) = channel();
        let (fetch, _) = channel();
        let (updates, _) = channel();
        let helper = Helper { prog: "yay".into(), aur: true };
        let mut a = App::new(Senders { pac, search, fetch, updates }, helper);
        a.handle(Msg::Loaded(Ok(Snapshot {
            sync: vec![
                pkg("extra", "neovim", "1", "Fork of Vim"),
                pkg("extra", "gvim", "1", "Vi Improved"),
                pkg("extra", "vim", "2", "Vi Improved"),
                pkg("extra", "vim-ale", "1", "linter"),
                pkg("extra", "nano", "1", "editor"),
            ],
            local: vec![pkg("extra", "vim", "1", "Vi Improved"), pkg(pac::FOREIGN, "yay", "1", "")],
        })));
        (a, rx)
    }

    fn press(a: &mut App, s: &str) -> Option<Action> {
        s.chars().map(|c| a.key(KeyCode::Char(c).into())).last().flatten()
    }

    fn names(a: &App) -> Vec<&str> {
        a.view().rows.iter().map(|&r| a.ident(r).1).collect()
    }

    #[test]
    fn ranks_exact_prefix_substring_description() {
        let (mut a, _rx) = app();
        press(&mut a, "vim");
        assert_eq!(names(&a), ["vim", "vim-ale", "gvim", "neovim"]);
        press(&mut a, " fork");
        assert_eq!(names(&a), ["neovim"]);
    }

    #[test]
    fn debounced_aur_search_ignores_stale_results() {
        let (mut a, rx) = app();
        press(&mut a, "vim");
        assert!(rx.try_recv().is_err());
        a.tick(Instant::now() + SEARCH_DEBOUNCE);
        assert!(matches!(rx.try_recv(), Ok(Job::Search(t)) if t == "vim"));
        let p = AurPkg { name: "vim-git".into(), ..AurPkg::default() };
        a.handle(Msg::AurSearch(Ok(vec![p.clone()]), "vi".into()));
        assert!(a.aur.is_empty() && a.searching);
        a.handle(Msg::AurSearch(Ok(vec![p]), "vim".into()));
        assert_eq!(names(&a), ["vim", "vim-ale", "vim-git", "gvim", "neovim"]);
        assert!(!a.searching);
    }

    fn update(repo: &str, name: &str) -> Update {
        Update {
            name: name.into(),
            old: "1".into(),
            new: "2".into(),
            repo: repo.into(),
            size: 0,
            ignored: false,
        }
    }

    #[test]
    fn refuses_partial_upgrades_but_allows_aur() {
        let (mut a, _rx) = app();
        let list = vec![update("extra", "vim"), update("aur", "yay")];
        a.handle(Msg::Updates(Updates { list, errors: vec![] }));
        a.key(KeyCode::Esc.into());
        press(&mut a, "3");
        assert!(press(&mut a, "i").is_none());
        assert!(a.status.contains("partial upgrade"));
        let Some(Action::Run(c)) = press(&mut a, "ji") else { panic!() };
        assert_eq!(c[0].args, ["-S", "aur/yay"]);
    }

    #[test]
    fn installed_updates_disappear_after_reload() {
        let (mut a, _rx) = app();
        a.handle(Msg::Updates(Updates { list: vec![update("extra", "vim")], errors: vec![] }));
        assert_eq!(a.update_list().len(), 1);
        let local = vec![pkg("extra", "vim", "2", "")];
        a.handle(Msg::Loaded(Ok(Snapshot { sync: vec![], local })));
        assert!(a.update_list().is_empty());
        assert!(a.views[2].rows.is_empty());
    }

    #[test]
    fn preview_switches_files_and_keeps_scroll() {
        let (mut a, _rx) = app();
        a.key(KeyCode::Esc.into());
        a.preview = Some(Preview { name: "x".into(), files: None, cur: 0 });
        a.key(KeyCode::Tab.into());
        press(&mut a, "j"); // nothing loaded yet
        let files = ["PKGBUILD", "x.install"].map(|n| File::new(n, b"1\n2\n3\n", false, false)).into();
        a.handle(Msg::Files(Ok(files), "x".into()));
        let at = |a: &App| {
            let f = a.preview.as_ref().unwrap().file().unwrap();
            (f.name.clone(), f.scroll)
        };
        press(&mut a, "jjjj");
        assert_eq!(at(&a), ("PKGBUILD".into(), 2));
        a.key(KeyCode::Tab.into());
        assert_eq!(at(&a), ("x.install".into(), 0));
        a.key(KeyCode::BackTab.into());
        assert_eq!(at(&a), ("PKGBUILD".into(), 2));
    }

    #[test]
    fn marks_select_several_targets() {
        let (mut a, _rx) = app();
        a.key(KeyCode::Esc.into());
        let Some(Action::Run(c)) = press(&mut a, "  i") else { panic!() };
        assert_eq!(c.len(), 1);
        assert!(c[0].args.ends_with(&["-S".into(), "extra/gvim".into(), "extra/neovim".into()]));
        assert!(press(&mut a, "x").is_none(), "neither is installed");
    }
}
