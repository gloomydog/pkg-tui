//! UI language: Japanese by default, English on request.

use std::{
    env, fs, io,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

static ENGLISH: AtomicBool = AtomicBool::new(false);

pub fn t(ja: &'static str, en: &'static str) -> &'static str {
    if ENGLISH.load(Relaxed) { en } else { ja }
}

/// `format!` with one template per language.
#[macro_export]
macro_rules! tf {
    ($ja:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if $crate::lang::english() { format!($en $(, $arg)*) } else { format!($ja $(, $arg)*) }
    };
}

pub fn english() -> bool {
    ENGLISH.load(Relaxed)
}

fn file() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("pkg-tui/lang"))
}

/// Restore the saved choice.
pub fn load() {
    let saved = file().and_then(|f| fs::read_to_string(f).ok());
    ENGLISH.store(saved.is_some_and(|s| s.trim() == "en"), Relaxed);
}

/// Switch language and remember it.
pub fn toggle() -> io::Result<()> {
    let en = !ENGLISH.fetch_xor(true, Relaxed);
    let Some(f) = file() else { return Ok(()) };
    if let Some(dir) = f.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(f, if en { "en\n" } else { "ja\n" })
}
