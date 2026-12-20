//! Sanitising and light highlighting of the files in AUR repositories.

use crate::tf;
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthChar;

const KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "case", "esac",
    "local", "return", "function", "export", "cd", "install", "make", "curl", "wget", "eval",
    "sudo", "rm",
];

/// These files are untrusted. Make characters that could hide or reorder code
/// visible instead of passing them to the terminal.
fn clean(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for c in line.chars() {
        match c {
            ' '..='~' => out.push(c),
            '\t' => out.push_str("    "),
            c if hidden(c) => out.push_str(&format!("<U+{:04X}>", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Characters that show as nothing or as a blank, or change the text direction.
fn hidden(c: char) -> bool {
    c.width().unwrap_or(0) == 0
        || c.is_whitespace()
        || matches!(c, '\u{ad}' | '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
}

/// Longer lines are split, so that scrolling can reach every part of them.
const MAX_LINE: usize = 400;

pub struct File {
    pub name: String,
    /// Line number (none for continuations) and contents.
    pub lines: Vec<(Option<usize>, Line<'static>)>,
    pub scroll: usize,
    /// An install script, which pacman runs as root.
    pub root: bool,
}

impl File {
    pub fn new(name: &str, data: &[u8], truncated: bool, root: bool) -> File {
        let mut file = File {
            name: clean(name),
            lines: Vec::new(),
            scroll: 0,
            root,
        };
        // Bash skips NUL bytes, so they must not make a script unreadable here.
        let script = root || name == "PKGBUILD" || data.starts_with(b"#!");
        if data.contains(&0) && !script {
            let n = data.len();
            let more = if truncated { "+" } else { "" };
            let note = tf!("(バイナリ {n}{more} バイト)", "(binary, {n}{more} bytes)");
            file.lines.push((None, Line::raw(note)));
            return file;
        }
        let src = String::from_utf8_lossy(data);
        let shell = root
            || name == "PKGBUILD"
            || [".sh", ".bash", ".hook"].iter().any(|e| name.ends_with(e))
            || src.starts_with("#!") && src.lines().next().is_some_and(|l| l.ends_with("sh"));
        let diff = [".patch", ".diff"].iter().any(|e| name.ends_with(e));
        let mut quote = None;
        for (i, line) in src.lines().enumerate() {
            let chars: Vec<char> = clean(line).chars().collect();
            let color = match chars.first() {
                Some('+') if diff => Some(Color::Green),
                Some('-') if diff => Some(Color::Red),
                Some('@') if diff => Some(Color::Cyan),
                _ => None,
            };
            let mut no = Some(i + 1);
            let mut rest = &chars[..];
            loop {
                let (part, tail) = rest.split_at(rest.len().min(MAX_LINE));
                let text: String = part.iter().collect();
                let line = if shell {
                    Line::from(spans(&text, &mut quote))
                } else {
                    Line::styled(text, color.map_or(Style::new(), |c| Style::new().fg(c)))
                };
                file.lines.push((no.take(), line));
                rest = tail;
                if rest.is_empty() {
                    break;
                }
            }
        }
        if truncated {
            let note = tf!("… 長いため以降は省略", "… truncated, the file is longer than this");
            file.lines.push((None, Line::raw(note).style(Style::new().fg(Color::Red))));
        }
        file
    }
}

/// An entry of the snapshot as downloaded.
pub struct Raw {
    pub name: String,
    pub data: Vec<u8>,
    pub truncated: bool,
}

/// Values assigned to `install`. The PKGBUILD may build the name from
/// variables; .SRCINFO has it resolved, but could be out of step. Use both.
fn install_names(raw: &[Raw]) -> Vec<String> {
    let mut names = Vec::new();
    for f in raw.iter().filter(|f| f.name == "PKGBUILD" || f.name == ".SRCINFO") {
        for line in String::from_utf8_lossy(&f.data).lines() {
            if let Some(v) = line.trim().strip_prefix("install")
                && let Some(v) = v.trim_start().strip_prefix('=')
            {
                names.push(v.trim().replace(['"', '\''], ""));
            }
        }
    }
    names
}

/// Prepare for display, ordered by importance: PKGBUILD, what runs as root,
/// sources, metadata.
pub fn load(raw: Vec<Raw>) -> Vec<File> {
    let named = install_names(&raw);
    let mut files: Vec<File> = raw
        .iter()
        .map(|f| {
            let root = f.name.ends_with(".install") || named.contains(&f.name);
            File::new(&f.name, &f.data, f.truncated, root)
        })
        .collect();
    files.sort_by_cached_key(|f| {
        let class = match f.name.as_str() {
            "PKGBUILD" => 0,
            _ if f.root => 1,
            n if n.starts_with('.') => 3,
            _ => 2,
        };
        (class, f.name.clone())
    });
    files
}

/// `quote` carries an open string over to the next line.
fn spans(line: &str, quote: &mut Option<char>) -> Vec<Span<'static>> {
    let c: Vec<char> = line.chars().collect();
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut push = |s: &[char], color: Option<Color>| {
        let style = color.map_or(Style::new(), |c| Style::new().fg(c));
        match out.last_mut() {
            Some(l) if l.style == style => l.content.to_mut().extend(s),
            _ => out.push(Span::styled(s.iter().collect::<String>(), style)),
        }
    };
    let mut i = 0;
    while i < c.len() {
        let start = i;
        let ch = c[i];
        i += 1;
        if ch == '\\' && *quote != Some('\'') {
            i = (i + 1).min(c.len());
            push(&c[start..i], quote.map(|_| Color::Green));
        } else if ch == '$' && *quote != Some('\'') {
            if c.get(i) == Some(&'{') {
                while i < c.len() && c[i] != '}' {
                    i += 1;
                }
                i = (i + 1).min(c.len());
            } else {
                while i < c.len() && word(c[i]) {
                    i += 1;
                }
            }
            push(&c[start..i], Some(Color::Cyan));
        } else if let Some(q) = *quote {
            if ch == q {
                *quote = None;
            }
            push(&c[start..i], Some(Color::Green));
        } else if ch == '"' || ch == '\'' {
            *quote = Some(ch);
            push(&c[start..i], Some(Color::Green));
        } else if ch == '#' && (start == 0 || c[start - 1].is_whitespace()) {
            push(&c[start..], Some(Color::DarkGray));
            break;
        } else if word(ch) {
            while i < c.len() && (word(c[i]) || c[i] == '-') {
                i += 1;
            }
            let w: String = c[start..i].iter().collect();
            let color = match c.get(i) {
                Some('=') => Some(Color::Yellow),
                Some('+') if c.get(i + 1) == Some(&'=') => Some(Color::Yellow),
                Some('(') if c.get(i + 1) == Some(&')') => Some(Color::Blue),
                _ if KEYWORDS.contains(&w.as_str()) => Some(Color::Magenta),
                _ => None,
            };
            push(&c[start..i], color);
        } else {
            push(&c[start..i], None);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn shell(src: &str) -> Vec<Line<'static>> {
        File::new("PKGBUILD", src.as_bytes(), false, false).lines.into_iter().map(|l| l.1).collect()
    }

    #[test]
    fn text_survives_highlighting() {
        let src = "pkgname=('a' \"b${x}\")\nbuild() {\n  cd \"$srcdir\" # go\n  echo \\\"日本 ${open\n}\\";
        let got: Vec<_> = shell(src).iter().map(text).collect();
        assert_eq!(got, src.lines().collect::<Vec<_>>());
    }

    #[test]
    fn hidden_characters_become_visible() {
        assert_eq!(text(&shell("a\u{202e}b\u{1b}[2J")[0]), "a<U+202E>b<U+001B>[2J");
    }

    #[test]
    fn strings_span_lines() {
        let l = shell("x='a\nb' c");
        assert_eq!(l[1].spans[0].style.fg, Some(Color::Green));
        assert_eq!(l[1].spans[1].style.fg, None);
    }

    #[test]
    fn long_lines_are_split_without_loss() {
        let src = format!("{}; evil", " ".repeat(5000));
        let f = File::new("PKGBUILD", src.as_bytes(), false, false);
        assert_eq!(f.lines[0].0, Some(1));
        assert!(f.lines[1..].iter().all(|l| l.0.is_none()));
        assert_eq!(f.lines.iter().map(|l| text(&l.1)).collect::<String>(), src);
    }

    #[test]
    fn install_scripts_come_second_whatever_their_name() {
        let f = |n: &str, s: &str| Raw { name: n.into(), data: s.into(), truncated: false };
        let files = load(vec![
            f(".SRCINFO", "pkgbase = x\n\tinstall = x.sh\n"),
            f("a.patch", "+x"),
            f("setup", "post_install() { :; }"),
            f("x.sh", "post_install() { :; }"),
            f("PKGBUILD", "pkgname=x\n  install='setup'\ninstall=$pkgname.sh\n"),
        ]);
        let got: Vec<_> = files.iter().map(|f| (f.name.as_str(), f.root)).collect();
        let want = [("PKGBUILD", false), ("setup", true), ("x.sh", true), ("a.patch", false), (".SRCINFO", false)];
        assert_eq!(got, want);
    }

    #[test]
    fn binary_files_are_not_dumped() {
        let f = File::new("x.png", b"\x89\0\x01", false, false);
        assert!(!text(&f.lines[0].1).contains("U+"));
    }

    #[test]
    fn nul_bytes_cannot_hide_a_script() {
        for (name, root) in [("PKGBUILD", false), ("setup", true)] {
            let f = File::new(name, b"a\n\0evil\n", false, root);
            assert_eq!(text(&f.lines[1].1), "<U+0000>evil");
        }
    }

    #[test]
    fn blank_and_zero_width_characters_are_shown() {
        for c in "\u{3164}\u{e0041}\u{fe0f}\u{34f}\u{a0}\u{3000}\u{2800}\u{85}\u{180e}".chars() {
            assert_eq!(clean(&c.to_string()), format!("<U+{:04X}>", c as u32));
        }
        assert_eq!(clean("日本語 é ─"), "日本語 é ─");
    }
}
