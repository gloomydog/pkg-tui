//! Builds the commands that change the system. They run in the foreground so
//! the helper's own prompts and confirmations stay in charge.

use crate::{lang::t, tf};
use std::{collections::BTreeSet, path::Path};

/// Commands to run in order, stopping at the first failure.
type Cmds = Result<Vec<Cmd>, String>;

#[derive(Debug, PartialEq)]
pub struct Cmd {
    pub prog: String,
    pub args: Vec<String>,
}

pub struct Helper {
    pub prog: String,
    /// Whether it can build AUR packages.
    pub aur: bool,
}

impl Helper {
    /// `$PKG_TUI_HELPER`, else yay, else paru, else plain pacman.
    pub fn detect() -> Helper {
        if let Ok(prog) = std::env::var("PKG_TUI_HELPER")
            && !prog.is_empty()
        {
            let aur = Path::new(&prog).file_name().is_none_or(|n| n != "pacman");
            return Helper { prog, aur };
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        for prog in ["yay", "paru"] {
            if std::env::split_paths(&path).any(|d| d.join(prog).is_file()) {
                return Helper { prog: prog.into(), aur: true };
            }
        }
        Helper { prog: "pacman".into(), aur: false }
    }

    fn cmd(&self, op: &str, targets: Vec<String>) -> Cmd {
        if !self.aur {
            return pacman(&self.prog, op, targets);
        }
        // AUR helpers must not run as root and call sudo themselves.
        let args = [vec![op.to_string()], targets].concat();
        Cmd { prog: self.prog.clone(), args }
    }

    /// Repo packages go straight to pacman, only AUR ones through the helper.
    pub fn install(&self, targets: &BTreeSet<(String, String)>) -> Cmds {
        if targets.is_empty() {
            return Err(t("対象がありません", "Nothing selected").into());
        }
        let (mut repos, mut aur) = (Vec::new(), Vec::new());
        for (repo, name) in targets {
            check(name)?;
            let repo = if repo == crate::pac::FOREIGN { "aur" } else { repo };
            if repo == "aur" && !self.aur {
                return Err(t(
                    "AUR のインストールには yay か paru が必要です",
                    "Installing from the AUR needs yay or paru",
                )
                .into());
            }
            let list = if repo == "aur" { &mut aur } else { &mut repos };
            list.push(format!("{repo}/{name}"));
        }
        // Repos first: they may provide what the AUR packages build against.
        let mut cmds = Vec::new();
        if !repos.is_empty() {
            cmds.push(pacman("pacman", "-S", repos));
        }
        if !aur.is_empty() {
            cmds.push(self.cmd("-S", aur));
        }
        Ok(cmds)
    }

    pub fn remove(&self, names: &[String]) -> Cmds {
        names.iter().try_for_each(|n| check(n))?;
        Ok(vec![self.cmd("-Rs", names.to_vec())])
    }

    pub fn upgrade(&self) -> Cmd {
        self.cmd("-Syu", Vec::new())
    }
}

/// pacman, through sudo unless we are root already.
fn pacman(prog: &str, op: &str, targets: Vec<String>) -> Cmd {
    let args = [vec![op.to_string()], targets].concat();
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return Cmd { prog: prog.into(), args };
    }
    Cmd { prog: "sudo".into(), args: [vec![prog.to_string()], args].concat() }
}

/// AUR names come from the network; never let one be read as an option or path.
fn check(name: &str) -> Result<(), String> {
    let ok = !name.starts_with(['-', '.'])
        && !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"@._+-".contains(&b));
    if ok { Ok(()) } else { Err(tf!("不正なパッケージ名: {name:?}", "Invalid package name: {name:?}")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_repo_and_aur_targets() {
        let yay = Helper { prog: "yay".into(), aur: true };
        let t = |l: &[(&str, &str)]| l.iter().map(|(r, n)| (r.to_string(), n.to_string())).collect();
        let repo = pacman("pacman", "-S", vec!["core/acl".into(), "extra/vim".into()]);
        let aur = Cmd { prog: "yay".into(), args: vec!["-S".into(), "aur/paru".into()] };
        let mixed = yay.install(&t(&[("aur", "paru"), ("core", "acl"), ("extra", "vim")]));
        assert_eq!(mixed.unwrap(), [repo, aur]);
        assert_eq!(yay.install(&t(&[("aur", "paru")])).unwrap().len(), 1);
        let plain = Helper { prog: "pacman".into(), aur: false };
        assert!(plain.install(&t(&[("core", "acl"), ("aur", "paru")])).is_err());
    }

    #[test]
    fn rejects_names_that_look_like_options() {
        for bad in ["", "-Rdd", "--overwrite=*", "../x", "a b", "a/b"] {
            assert!(check(bad).is_err(), "{bad}");
        }
        for good in ["libc++", "gtk2+extra", "r-a.b_c", "a@1"] {
            assert!(check(good).is_ok(), "{good}");
        }
    }
}
