mod app;
mod archive;
mod aur;
mod code;
mod helper;
mod lang;
mod pac;
mod syncdb;
mod ui;

use app::{Action, App, Senders};
use helper::{Cmd, Helper};
use lang::t;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use std::{
    io::{self, Write},
    process::Command,
    sync::mpsc::channel,
    thread,
    time::{Duration, Instant},
};

/// Replies from the worker threads.
#[allow(clippy::large_enum_variant)] // a few per second at most
pub enum Msg {
    Loaded(Result<pac::Snapshot, String>),
    Detail(pac::Key, pac::Rows),
    AurSearch(Result<Vec<aur::AurPkg>, String>, String),
    AurInfo(Result<Option<aur::AurPkg>, String>, String),
    Files(Result<Vec<code::File>, String>, String),
    Updates(pac::Updates),
    Skipped,
}

fn main() -> io::Result<()> {
    lang::load();
    if let Some(arg) = std::env::args().nth(1) {
        match arg.as_str() {
            "-V" | "--version" => println!("pkg-tui {}", env!("CARGO_PKG_VERSION")),
            _ => println!(
                "{}",
                t(
                    "使い方: pkg-tui\n\npacman / AUR の TUI フロントエンド。起動後 ? でキー操作、L で言語切替。\n\n\
                     環境変数:\n  PKG_TUI_HELPER  使用するヘルパー (既定: yay, paru, pacman の順に検出)",
                    "Usage: pkg-tui\n\nTUI front end for pacman and the AUR. Press ? for keys, L to switch language.\n\n\
                     Environment:\n  PKG_TUI_HELPER  helper to use (default: first of yay, paru, pacman)",
                )
            ),
        }
        return Ok(());
    }

    let (tx, rx) = channel();
    let (pac_tx, pac_rx) = channel();
    let (search_tx, search_rx) = channel();
    let (fetch_tx, fetch_rx) = channel();
    let (upd_tx, upd_rx) = channel();
    let t = tx.clone();
    thread::spawn(move || pac::worker(pac_rx, t));
    let t = tx.clone();
    thread::spawn(move || aur::worker(search_rx, t, true));
    let t = tx.clone();
    thread::spawn(move || aur::worker(fetch_rx, t, false));
    thread::spawn(move || {
        for foreign in upd_rx {
            let _ = tx.send(Msg::Updates(pac::check_updates(foreign)));
        }
    });

    let senders = Senders { pac: pac_tx, search: search_tx, fetch: fetch_tx, updates: upd_tx };
    let mut app = App::new(senders, Helper::detect());
    let mut term = ratatui::try_init()?;
    let mut dirty = true;
    let result = loop {
        if dirty && let Err(e) = term.draw(|f| ui::draw(f, &mut app)) {
            break Err(e);
        }
        dirty = false;

        // Block on the terminal. Only poll the workers while one owes a reply,
        // so an idle window uses no CPU.
        let mut wait = match app.pending {
            0 => Duration::from_secs(3600),
            _ => Duration::from_millis(10),
        };
        if let Some(d) = app.deadline() {
            wait = wait.min(d.saturating_duration_since(Instant::now()));
        }
        let mut action = None;
        let mut ready = event::poll(wait);
        while let Ok(true) = ready {
            match event::read() {
                Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => action = app.key(k),
                Ok(_) => {}
                Err(e) => {
                    ready = Err(e);
                    break;
                }
            }
            dirty = true;
            if action.is_some() {
                break;
            }
            ready = event::poll(Duration::ZERO);
        }
        if let Err(e) = ready {
            break Err(e);
        }
        while let Ok(msg) = rx.try_recv() {
            app.handle(msg);
            dirty = true;
        }
        dirty |= app.tick(Instant::now());

        match action {
            Some(Action::Quit) => break Ok(()),
            Some(Action::Run(cmds)) => {
                ratatui::restore();
                let (ok, status) = run(&cmds);
                term = ratatui::try_init()?;
                term.clear()?;
                app.finished(ok, status);
                dirty = true;
            }
            Some(Action::Language) => {
                let saved = lang::toggle();
                app.language_changed();
                if let Err(e) = saved {
                    app.status = tf!("設定を保存できません: {e}", "Cannot save the setting: {e}");
                }
            }
            None => {}
        }
    };
    ratatui::restore();
    if let Err(e) = result {
        eprintln!("pkg-tui: {e}");
        std::process::exit(1);
    }
    // Skip tearing down tens of thousands of strings and the worker threads.
    std::process::exit(0)
}

extern "C" fn ignore(_: libc::c_int) {}

/// Run commands in the foreground on the normal screen, until one fails.
fn run(cmds: &[Cmd]) -> (bool, String) {
    let (mut ok, mut status) = (true, String::new());
    for cmd in cmds {
        (ok, status) = run_one(cmd);
        if !ok {
            break;
        }
    }
    print!("\n{status}\n{} ", t("Enter で戻る", "Press Enter to return"));
    let _ = io::stdout().flush();
    // Raw mode discards nothing typed ahead but avoids echo.
    if ratatui::crossterm::terminal::enable_raw_mode().is_ok() {
        while let Ok(ev) = event::read() {
            if matches!(ev, Event::Key(k) if matches!(k.code, KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q'))) {
                break;
            }
        }
    }
    (ok, status)
}

fn run_one(cmd: &Cmd) -> (bool, String) {
    let shown = format!("{} {}", cmd.prog, cmd.args.join(" "));
    println!("\x1b[1m$ {shown}\x1b[0m");
    // ^C should stop the child, not us. A handler (unlike SIG_IGN) is reset
    // on exec, so the child still gets the default behaviour.
    let handler = ignore as extern "C" fn(libc::c_int);
    // SAFETY: the handler does nothing and is therefore async-signal-safe.
    let old = unsafe { libc::signal(libc::SIGINT, handler as libc::sighandler_t) };
    let res = Command::new(&cmd.prog).args(&cmd.args).status();
    unsafe { libc::signal(libc::SIGINT, old) };
    match res {
        Ok(s) if s.success() => (true, tf!("完了: {shown}", "Done: {shown}")),
        Ok(s) => (false, tf!("失敗 ({s}): {shown}", "Failed ({s}): {shown}")),
        Err(e) => (false, tf!("{} を実行できません: {e}", "Cannot run {}: {e}", cmd.prog)),
    }
}
