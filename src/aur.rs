//! AUR RPC and PKGBUILD access.

use crate::{
    Msg,
    archive::{self, Source},
    code::{self, File, Raw},
    lang::t,
    pac::Update,
    tf,
};
use curl::easy::Easy;
use serde::Deserialize;
use std::{
    sync::mpsc::{Receiver, Sender},
    time::Duration,
};

const BASE: &str = "https://aur.archlinux.org";
/// Upper bounds on what a preview downloads, and shows of each file.
const MAX_SNAPSHOT: usize = 32 << 20;
const MAX_FILE: usize = 1 << 20;
const MAX_TOTAL: usize = 32 << 20;
const MAX_FILES: usize = 2000;
/// Names per info request; keeps the URL well below the server's limit.
const INFO_CHUNK: usize = 100;

#[derive(Deserialize, Clone, Default, Debug)]
#[serde(rename_all = "PascalCase", default)]
pub struct AurPkg {
    pub name: String,
    pub package_base: String,
    pub version: String,
    pub description: Option<String>,
    #[serde(rename = "URL")]
    pub url: Option<String>,
    pub maintainer: Option<String>,
    pub num_votes: u32,
    pub popularity: f64,
    pub out_of_date: Option<i64>,
    pub last_modified: i64,
    pub license: Vec<String>,
    pub depends: Vec<String>,
    pub make_depends: Vec<String>,
    pub opt_depends: Vec<String>,
    pub conflicts: Vec<String>,
    pub provides: Vec<String>,
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    results: Vec<AurPkg>,
    error: Option<String>,
}

pub enum Job {
    Search(String),
    Info(String),
    Files { name: String, base: Option<String> },
}

/// One HTTP client. The handle is reused so connections are kept alive.
pub struct Client(Easy);

impl Client {
    pub fn new() -> Self {
        Client(Easy::new())
    }

    fn get(&mut self, url: &str) -> Result<Vec<u8>, String> {
        let mut body = Vec::new();
        self.fetch(url, &mut body).map_err(|e| match e.extra_description() {
            Some(x) => format!("AUR: {x}"),
            None => format!("AUR: {}", e.description()),
        })?;
        match self.0.response_code() {
            Ok(200) => Ok(body),
            Ok(404) => Err(t("AUR に見つかりません", "Not found in the AUR").into()),
            Ok(429) => Err(t("AUR: リクエスト制限に達しました", "AUR: rate limit reached").into()),
            Ok(c) => Err(format!("AUR: HTTP {c}")),
            Err(e) => Err(e.to_string()),
        }
    }

    fn fetch(&mut self, url: &str, body: &mut Vec<u8>) -> Result<(), curl::Error> {
        let e = &mut self.0;
        e.url(url)?;
        e.useragent(concat!("pkg-tui/", env!("CARGO_PKG_VERSION")))?;
        e.accept_encoding("")?;
        e.connect_timeout(Duration::from_secs(8))?;
        e.timeout(Duration::from_secs(25))?;
        let mut t = e.transfer();
        t.write_function(|d| {
            if body.len() + d.len() > MAX_SNAPSHOT {
                return Ok(0); // makes curl abort the transfer
            }
            body.extend_from_slice(d);
            Ok(d.len())
        })?;
        t.perform()
    }

    fn rpc(&mut self, path: &str) -> Result<Vec<AurPkg>, String> {
        let body = self.get(&format!("{BASE}/rpc/v5/{path}"))?;
        let r: Reply = serde_json::from_slice(&body).map_err(|e| format!("AUR: {e}"))?;
        match r.error {
            Some(e) if e.contains("Too many") => {
                Err(t(
                    "AUR: 該当が多すぎます。語を絞ってください",
                    "AUR: too many results, be more specific",
                )
                .into())
            }
            Some(e) => Err(format!("AUR: {e}")),
            None => {
                let mut list = r.results;
                // Free text by strangers: it must not reorder the line it is on.
                for d in list.iter_mut().filter_map(|p| p.description.as_mut()) {
                    d.retain(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'));
                }
                Ok(list)
            }
        }
    }

    fn search(&mut self, term: &str) -> Result<Vec<AurPkg>, String> {
        self.rpc(&format!("search/{}?by=name-desc", encode(term)))
    }

    fn info<'a>(&mut self, names: impl Iterator<Item = &'a str>) -> Result<Vec<AurPkg>, String> {
        let q: Vec<_> = names.map(|n| format!("arg%5B%5D={}", encode(n))).collect();
        self.rpc(&format!("info?{}", q.join("&")))
    }

    /// Every file of the package repository, from one snapshot so they match.
    fn files(&mut self, name: &str, base: Option<String>) -> Result<Vec<File>, String> {
        let base = match base {
            Some(b) => b,
            None => {
                let found = self.info([name].into_iter())?;
                found.into_iter().next().ok_or(t("AUR に見つかりません", "Not found in the AUR"))?.package_base
            }
        };
        let url = format!("{BASE}/cgit/aur.git/snapshot/{}.tar.gz", encode(&base));
        let body = self.get(&url)?;
        let files = read_snapshot(&body).map_err(|e| format!("AUR: {e}"))?;
        if files.is_empty() {
            return Err(tf!("AUR: {base} にファイルがありません", "AUR: {base} has no files"));
        }
        Ok(code::load(files))
    }
}

/// Unpack in memory. A small download can inflate enormously, so the total is
/// bounded too; files past the bound are still listed, marked as truncated.
fn read_snapshot(body: &[u8]) -> Result<Vec<Raw>, String> {
    let mut files: Vec<Raw> = Vec::new();
    let mut left = MAX_TOTAL;
    archive::each(Source::Memory(body), MAX_FILE, |i| {
        // Strip the leading "<base>/".
        let path = i.path.split_once('/').map_or(i.path, |p| p.1);
        if path.is_empty() || path.ends_with('/') {
            return true;
        }
        let (data, truncated) = match i.symlink {
            Some(to) => (format!("-> {to}").into_bytes(), false),
            None => {
                let n = i.data.len().min(left);
                (i.data[..n].to_vec(), i.truncated || n < i.data.len())
            }
        };
        left = left.saturating_sub(data.len());
        files.push(Raw { name: path.into(), data, truncated });
        files.len() <= MAX_FILES
    })?;
    if files.len() > MAX_FILES {
        return Err(t("ファイル数が多すぎます", "too many files").into());
    }
    Ok(files)
}

/// Compare installed foreign packages with the AUR.
pub fn updates(foreign: &[(String, String)]) -> Result<Vec<Update>, String> {
    let mut client = Client::new();
    let mut out = Vec::new();
    for chunk in foreign.chunks(INFO_CHUNK) {
        for p in client.info(chunk.iter().map(|(n, _)| n.as_str()))? {
            let Some((_, old)) = chunk.iter().find(|(n, _)| *n == p.name) else { continue };
            if alpm::vercmp(p.version.as_str(), old.as_str()).is_gt() {
                out.push(Update {
                    name: p.name,
                    old: old.clone(),
                    new: p.version,
                    repo: "aur".into(),
                    size: 0,
                    ignored: false,
                });
            }
        }
    }
    Ok(out)
}

/// Serve jobs until the channel closes. Every job yields exactly one message.
/// With `latest_only`, queued jobs that were superseded are skipped.
pub fn worker(rx: Receiver<Job>, tx: Sender<Msg>, latest_only: bool) {
    let mut client = Client::new();
    while let Ok(mut job) = rx.recv() {
        if latest_only {
            while let Ok(newer) = rx.try_recv() {
                job = newer;
                let _ = tx.send(Msg::Skipped);
            }
        }
        let msg = match job {
            Job::Search(term) => Msg::AurSearch(client.search(&term), term),
            Job::Info(name) => {
                let r = client.info([name.as_str()].into_iter());
                Msg::AurInfo(r.map(|v| v.into_iter().next()), name)
            }
            Job::Files { name, base } => Msg::Files(client.files(&name, base), name),
        };
        if tx.send(msg).is_err() {
            return;
        }
    }
}

fn encode(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_reserved_characters() {
        assert_eq!(encode("libc++ a/b&c"), "libc%2B%2B%20a%2Fb%26c");
    }

    #[test]
    fn parses_null_and_missing_fields() {
        let r: Reply = serde_json::from_str(
            r#"{"resultcount":1,"results":[{"Name":"x","PackageBase":"y","Version":"1-1",
               "Description":null,"URL":null,"Maintainer":null,"OutOfDate":null,"NumVotes":3,
               "Popularity":0}],"type":"search","version":5}"#,
        )
        .unwrap();
        assert_eq!(r.results[0].package_base, "y");
        assert!(r.error.is_none());
    }
}
