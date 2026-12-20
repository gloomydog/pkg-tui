use crate::{
    app::{App, Filter, Preview, Row, TABS, Tab},
    code::File,
    lang::t,
    pac, tf,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};

const HELP_JA: &str = " 1 2 3 / Tab    検索 / インストール済み / 更新
 /              検索語を入力 (Enter・Esc で一覧へ)
 j k g G ^d ^u  移動
 J K            詳細をスクロール
 Space          複数選択 (Esc で解除)
 i              インストール
 x              削除 (不要になる依存も: -Rs)
 u              システム全体を更新 (-Syu)
 p / Enter      AUR のファイルを表示 (PKGBUILD, .install, パッチ等)
                表示中は Tab でファイル切替
 R              更新を再確認
 f              絞り込み: 全て→明示的→外部(AUR)→孤児
 s              サイズ順 / 名前順
 L              言語切替 (English)
 q              終了

 実行前の確認はヘルパー (yay など) が行います";

const HELP_EN: &str = " 1 2 3 / Tab    search / installed / updates
 /              type a query (Enter or Esc returns to the list)
 j k g G ^d ^u  move
 J K            scroll the details
 Space          mark several (Esc clears)
 i              install
 x              remove, with unneeded dependencies (-Rs)
 u              upgrade the whole system (-Syu)
 p / Enter      show AUR files (PKGBUILD, .install, patches)
                Tab switches between files there
 R              check for updates again
 f              filter: all, explicit, foreign (AUR), orphans
 s              sort by size / name
 L              switch language (日本語)
 q              quit

 The helper (yay etc.) asks for confirmation before acting";

pub fn draw(f: &mut Frame, app: &mut App) {
    let [head, body, foot] =
        Layout::vertical([Constraint::Length(2), Constraint::Min(1), Constraint::Length(1)])
            .areas(f.area());
    header(f, app, head);
    if let Some(p) = &app.preview {
        app.page = body.height.saturating_sub(1) as usize;
        preview(f, p, body);
    } else {
        let (list_area, detail_area) = if body.width >= 100 {
            let [l, d] =
                Layout::horizontal([Constraint::Percentage(58), Constraint::Min(1)]).areas(body);
            (l, d)
        } else {
            let [l, d] =
                Layout::vertical([Constraint::Percentage(60), Constraint::Min(1)]).areas(body);
            (l, d)
        };
        list(f, app, list_area);
        detail(f, app, detail_area, body.width >= 100);
    }
    footer(f, app, foot);
    if app.help {
        let help = t(HELP_JA, HELP_EN);
        let (w, h) = (70, help.lines().count() as u16 + 2);
        let area = f.area().centered(Constraint::Max(w), Constraint::Max(h));
        f.render_widget(Clear, area);
        f.render_widget(Paragraph::new(help).block(Block::bordered().title(t(" キー操作 ", " Keys "))), area);
    }
}

fn header(f: &mut Frame, app: &App, area: Rect) {
    let mut tabs = Vec::new();
    for (i, tab) in TABS.into_iter().enumerate() {
        let label = match tab {
            Tab::Search => t("検索", "Search").to_string(),
            Tab::Installed => format!("{} {}", t("インストール済み", "Installed"), app.snap.local.len()),
            Tab::Updates if app.checking => t("更新 …", "Updates …").into(),
            Tab::Updates if app.updates.is_some() => format!("{} {}", t("更新", "Updates"), app.update_list().len()),
            Tab::Updates => t("更新", "Updates").into(),
        };
        let s = Span::raw(format!(" {} {label} ", i + 1));
        tabs.push(if tab == app.tab { s.reversed().bold() } else { s.dim() });
        tabs.push(" ".into());
    }
    let v = app.view();
    let mut input = vec![
        Span::styled(" / ", if app.typing { Style::new().cyan().bold() } else { Style::new().dim() }),
        Span::raw(v.query.as_str()),
    ];
    if app.typing {
        input.push(Span::raw(" ").reversed());
    }
    let mut info = tf!("{} 件", "{} packages", v.rows.len());
    if app.tab == Tab::Installed {
        let filter = match app.filter {
            Filter::All => t("全て", "all"),
            Filter::Explicit => t("明示的", "explicit"),
            Filter::Foreign => t("外部(AUR)", "foreign (AUR)"),
            Filter::Orphan => t("孤児", "orphans"),
        };
        let total: i64 = v
            .rows
            .iter()
            .map(|r| if let Row::Local(i) = r { app.snap.local[*i].isize } else { 0 })
            .sum();
        let sort = if app.by_size { t("サイズ順", "by size") } else { t("名前順", "by name") };
        info = format!("[f] {filter}  [s] {sort}  {}  {info}", pac::human(total));
    } else if app.tab == Tab::Search && app.searching {
        info = tf!("AUR 検索中…  {info}", "searching the AUR…  {info}");
    }
    if !v.marks.is_empty() {
        info = tf!("選択 {}  {info}", "{} marked  {info}", v.marks.len());
    }
    let [top, bottom] = area.layout(&Layout::vertical([Constraint::Length(1); 2]));
    let tabs = Line::from(tabs);
    let switch = Line::raw(t("L: English ", "L: 日本語 ")).dim();
    let (used, w) = (tabs.width() as u16, switch.width() as u16);
    f.render_widget(tabs, top);
    if used + w <= top.width {
        f.render_widget(switch, Rect { x: top.right() - w, width: w, ..top });
    }
    f.render_widget(Line::from(input), bottom);
    let info = Line::from(format!(" {info} ")).dim().right_aligned();
    let w = (info.width() as u16).min(bottom.width);
    f.render_widget(info, Rect { x: bottom.right() - w, width: w, ..bottom });
}

fn repo_color(repo: &str) -> Color {
    match repo {
        "core" => Color::Red,
        "extra" => Color::Green,
        "multilib" => Color::Cyan,
        "aur" | pac::FOREIGN => Color::Magenta,
        _ => Color::Yellow,
    }
}

fn list(f: &mut Frame, app: &mut App, area: Rect) {
    let h = area.height as usize;
    app.page = h;
    let v = &mut app.views[app.tab as usize];
    // Only the visible window is ever formatted.
    v.offset = v.offset.clamp((v.sel + 1).saturating_sub(h), v.sel);
    let v = app.view();
    let rows = &v.rows[v.offset.min(v.rows.len())..(v.offset + h).min(v.rows.len())];
    if rows.is_empty() {
        let text = match app.tab {
            _ if !app.loaded => t("読み込み中…", "Loading…"),
            Tab::Updates if app.checking => t("更新を確認中…", "Checking for updates…"),
            Tab::Updates if app.updates.is_none() => t("R で更新を確認", "Press R to check for updates"),
            Tab::Updates if v.query.is_empty() => t("更新はありません", "Up to date"),
            _ => t("該当なし", "No matches"),
        };
        f.render_widget(Line::from(format!("  {text}")).dim(), area);
        return;
    }
    let idents: Vec<_> = rows.iter().map(|&r| app.ident(r)).collect();
    let name_w = idents.iter().map(|i| i.1.len()).max().unwrap_or(0).min(34);
    let repo_w = idents.iter().map(|i| i.0.len()).max().unwrap_or(0);
    let lines = rows.iter().zip(&idents).enumerate().map(|(n, (&row, &(repo, name)))| {
        let marked = v.marks.iter().any(|(r, m)| r == repo && m == name);
        let mut s = vec![
            Span::raw(if marked { "*" } else { " " }).yellow().bold(),
            Span::raw(format!("{repo:<repo_w$} ")).fg(repo_color(repo)),
            Span::raw(format!("{name:<name_w$} ")).bold(),
        ];
        describe(app, row, &mut s);
        let line = Line::from(s);
        if n + v.offset == v.sel {
            line.style(Style::new().add_modifier(Modifier::REVERSED))
        } else {
            line
        }
    });
    f.render_widget(Paragraph::new(lines.collect::<Vec<_>>()), area);
}

fn describe<'a>(app: &'a App, row: Row, s: &mut Vec<Span<'a>>) {
    let state = |s: &mut Vec<Span<'a>>, installed: Option<&str>, ver: &str| match installed {
        Some(i) if i == ver => s.push(Span::raw(t("[導入済] ", "[installed] ")).cyan()),
        Some(i) => s.push(Span::raw(tf!("[導入済 {i}] ", "[installed {i}] ")).yellow()),
        None => {}
    };
    match row {
        Row::Sync(i) => {
            let p = &app.snap.sync[i];
            s.push(Span::raw(format!("{} ", p.ver)).green());
            state(s, p.installed.as_deref(), &p.ver);
            s.push(Span::raw(p.desc.as_str()).dim());
        }
        Row::Aur(i) => {
            let p = &app.aur[i];
            s.push(Span::raw(format!("{} ", p.version)).green());
            if p.out_of_date.is_some() {
                s.push(Span::raw(t("[期限切れ] ", "[out of date] ")).red());
            }
            state(s, app.installed(&p.name).map(|l| l.ver.as_str()), &p.version);
            s.push(Span::raw(format!("+{} ", p.num_votes)).yellow());
            s.push(Span::raw(p.description.as_deref().unwrap_or("")).dim());
        }
        Row::Local(i) => {
            let p = &app.snap.local[i];
            if app.by_size {
                s.push(Span::raw(format!("{:>10} ", pac::human(p.isize))).yellow());
            }
            s.push(Span::raw(format!("{} ", p.ver)).green());
            if p.orphan {
                s.push(Span::raw(t("[孤児] ", "[orphan] ")).red());
            }
            s.push(Span::raw(p.desc.as_str()).dim());
        }
        Row::Update(i) => {
            let u = &app.update_list()[i];
            s.push(Span::raw(u.old.as_str()).red());
            s.push(Span::raw(" → ").dim());
            s.push(Span::raw(format!("{} ", u.new)).green());
            if u.ignored {
                s.push(Span::raw("[IgnorePkg] ").yellow());
            }
            if u.size > 0 {
                s.push(Span::raw(pac::human(u.size)).dim());
            }
        }
    }
}

fn detail(f: &mut Frame, app: &App, area: Rect, side: bool) {
    let block = Block::new().borders(if side { Borders::LEFT } else { Borders::TOP }).dim();
    let inner = block.inner(area);
    f.render_widget(block, area);
    let (Some(row), Some(key)) = (app.current(), app.current_key()) else { return };
    let (repo, name) = app.ident(row);
    let desc = match row {
        Row::Sync(i) => app.snap.sync[i].desc.as_str(),
        Row::Local(i) => app.snap.local[i].desc.as_str(),
        Row::Aur(i) => app.aur[i].description.as_deref().unwrap_or(""),
        Row::Update(_) => app.installed(name).map_or("", |p| &p.desc),
    };
    let mut lines = vec![
        Line::from(vec![Span::raw(name).bold(), Span::raw(format!("  {repo}")).fg(repo_color(repo))]),
        Line::raw(desc),
        Line::raw(""),
    ];
    match app.details.get(&key) {
        Some(Some(rows)) => {
            for (label, value) in rows {
                for (i, part) in value.lines().enumerate() {
                    let l = if i == 0 { format!("{label}: ") } else { "  ".into() };
                    lines.push(Line::from(vec![Span::raw(l).blue(), Span::raw(part)]));
                }
            }
        }
        _ => lines.push(Line::raw("…").dim()),
    }
    let p = Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((app.detail_scroll, 0));
    f.render_widget(p, inner.inner(ratatui::layout::Margin::new(1, 0)));
}

fn preview(f: &mut Frame, p: &Preview, area: Rect) {
    let block = Block::new().borders(Borders::TOP).title(format!(" AUR: {} ", p.name));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let file = match (&p.files, p.file()) {
        (Some(Err(e)), _) => return f.render_widget(Line::raw(format!("  {e}")).red(), inner),
        (Some(Ok(files)), Some(file)) => {
            let [bar, rest] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
            f.render_widget(file_tabs(files, p.cur, bar.width as usize), bar);
            (file, rest)
        }
        _ => {
            let text = t("  取得中…", "  Loading…");
            return f.render_widget(Line::raw(text).dim(), inner);
        }
    };
    let (file, area) = file;
    let w = file.lines.iter().rev().find_map(|l| l.0).unwrap_or(1).to_string().len();
    let lines = file.lines.iter().skip(file.scroll).take(area.height as usize);
    let lines = lines.map(|(no, l)| {
        let no = no.map(|n| n.to_string()).unwrap_or_default();
        let mut s = vec![Span::raw(format!("{no:>w$}  ")).dim()];
        s.extend(l.spans.iter().cloned());
        Line::from(s)
    });
    // Wrapped, so nothing can hide beyond the right edge.
    let text = Paragraph::new(lines.collect::<Vec<_>>()).wrap(Wrap { trim: false });
    f.render_widget(text, area);
}

/// File names; leading ones are dropped until the current one fits.
fn file_tabs(files: &[File], cur: usize, width: usize) -> Line<'_> {
    let tab = |(i, f): (usize, &'_ File)| {
        let s = Span::raw(format!(" {} ", f.name));
        let s = if f.root { s.yellow().bold() } else { s };
        if i == cur { s.reversed() } else { s }
    };
    let pos = format!(" {}/{} ", cur + 1, files.len());
    let mut used = pos.len();
    let mut first = cur;
    for i in (0..=cur).rev() {
        used += Line::raw(files[i].name.as_str()).width() + 2;
        if used > width && i != cur {
            break;
        }
        first = i;
    }
    let mut line = Line::from(Span::raw(pos).dim());
    line.extend(files.iter().enumerate().skip(first).map(tab));
    line
}

fn footer(f: &mut Frame, app: &App, area: Rect) {
    let line = if !app.status.is_empty() {
        Line::raw(format!(" {}", app.status)).yellow()
    } else if let Some(p) = &app.preview {
        let keys = t(
            " Tab ファイル切替  j/k スクロール  i インストール  Esc 閉じる",
            " Tab next file  j/k scroll  i install  Esc close",
        );
        let files = p.files.as_ref().and_then(|f| f.as_ref().ok());
        let note = if p.file().is_some_and(|f| f.root) {
            t(" このスクリプトは pacman が root で実行します ", " pacman runs this script as root ")
        } else if files.is_some_and(|f| f.iter().any(|f| f.root)) {
            t(" root で実行される .install があります ", " has an install script that runs as root ")
        } else {
            ""
        };
        Line::from(vec![Span::raw(note).yellow().bold(), Span::raw(keys).dim()])
    } else if app.typing {
        Line::raw(t(
            " ↑↓ 移動  Enter 一覧へ  Tab 切替  ^C 終了",
            " ↑↓ move  Enter to list  Tab next tab  ^C quit",
        ))
        .dim()
    } else {
        Line::raw(t(
            " / 検索  i 導入  x 削除  u 全体更新  p PKGBUILD  Space 選択  ? ヘルプ  q 終了",
            " / search  i install  x remove  u upgrade  p PKGBUILD  Space mark  ? help  q quit",
        ))
        .dim()
    };
    f.render_widget(line, area);
}
