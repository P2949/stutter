//! The private redacted copy of a final bundle (PLAN 5, report gate): the same files with local paths, names, boot and
//! session identities, command lines, account numbers and secret-named values replaced, each file's digest listed, and
//! a scan of the result. Digests, versions and Nix store paths are provenance and are kept. Anything the scan still
//! finds refuses the copy: only the refusal is written then, naming the files and what kind of thing was found, never
//! the content.

use std::{collections::BTreeSet, fs::File, os::fd::AsFd};

use serde_json::{Value, json};

use super::super::super::report_store::{read_private, write_new};

const INDEX: &str = "redacted-index.json";
const SUMS: &str = "sha256sums";
const REFUSED: &str = "refused.json";
/// Key names whose values are never copied, whatever they hold.
const SECRET_KEYS: [&str; 5] = [
    "secret",
    "password",
    "cookie",
    "credential",
    "rollback_token",
];
const REPLACED_KEYS: [(&str, &str); 5] = [
    ("boot_id", "<BOOT>"),
    ("session_id", "<SESSION>"),
    ("cmdline", "<COMMAND>"),
    ("argv", "<COMMAND>"),
    ("authorization", "<SECRET>"),
];

/// The local names that must not appear.
#[derive(Clone, Debug, Default)]
pub struct Local {
    pub user: String,
    pub host: String,
}

impl Local {
    fn here() -> Self {
        Self {
            user: std::env::var("USER").unwrap_or_default(),
            host: std::fs::read_to_string("/proc/sys/kernel/hostname")
                .map(|name| name.trim().to_owned())
                .unwrap_or_default(),
        }
    }
}

/// A dot ends a word: a unit instance or a file is named `account.service`.
fn in_name(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

/// Where `name` stands as a whole word in `text`. Names shorter than three bytes are not words to look for.
fn words<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    let bytes = text.as_bytes();
    (name.len() >= 3)
        .then(|| text.match_indices(name))
        .into_iter()
        .flatten()
        .filter_map(move |(at, _)| {
            let end = at + name.len();
            ((at == 0 || !in_name(bytes[at - 1])) && (end == bytes.len() || !in_name(bytes[end])))
                .then_some(at)
        })
}

/// A path ends where a quote, space or closing bracket does.
fn ends_path(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ')' | ']' | '}' | ',' | ';')
}

/// Replace each private directory and everything up to the end of its path.
fn paths(text: &str) -> String {
    let mut out = text.to_owned();
    for (prefix, placeholder) in [
        ("/var/home/", "<HOME>"),
        ("/home/", "<HOME>"),
        ("/root/", "<HOME>"),
        ("/run/user/", "<RUNTIME>"),
        ("/tmp/", "<TMP>"),
    ] {
        while let Some(at) = out.find(prefix) {
            let rest = &out[at + prefix.len()..];
            let length = rest.find(ends_path).unwrap_or(rest.len());
            // Only the last component is kept: which file it was, not where it lay.
            let last = rest[..length]
                .rsplit_once('/')
                .map(|(_, file)| format!("/{file}"))
                .unwrap_or_default();
            out.replace_range(
                at..at + prefix.len() + length,
                &format!("{placeholder}{last}"),
            );
        }
    }
    out
}

/// A SteamID64: seventeen digits in the individual-account range, standing alone.
fn steam_ids(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    text.match_indices("7656119")
        .map(|(at, _)| at)
        .filter(|at| {
            let end = at + 17;
            end <= bytes.len()
                && bytes[*at..end].iter().all(u8::is_ascii_digit)
                && (*at == 0 || !bytes[at - 1].is_ascii_alphanumeric())
                && bytes.get(end).is_none_or(|b| !b.is_ascii_alphanumeric())
        })
        .collect()
}

fn emails(text: &str) -> Vec<(usize, usize)> {
    let local = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-');
    text.match_indices('@')
        .filter_map(|(at, _)| {
            let start = text[..at]
                .char_indices()
                .rev()
                .take_while(|(_, c)| local(*c))
                .last()
                .map(|(index, _)| index)?;
            let domain: String = text[at + 1..].chars().take_while(|c| local(*c)).collect();
            let domain = domain.trim_end_matches('.');
            let top = domain.rsplit_once('.')?.1;
            // A unit instance such as `name@user.service` is not an address.
            (top.len() >= 2
                && top.chars().all(|c| c.is_ascii_alphabetic())
                && !matches!(
                    top,
                    "service" | "scope" | "slice" | "socket" | "target" | "mount"
                ))
            .then_some((start, at + 1 + domain.len()))
        })
        .collect()
}

pub fn redact_text(text: &str, local: &Local) -> String {
    let mut out = paths(text);
    for (start, end) in emails(&out).into_iter().rev() {
        out.replace_range(start..end, "<EMAIL>");
    }
    for at in steam_ids(&out).into_iter().rev() {
        out.replace_range(at..at + 17, "<STEAMID>");
    }
    for (name, placeholder) in [(&local.user, "<USER>"), (&local.host, "<HOST>")] {
        let found: Vec<usize> = words(&out, name).collect();
        for at in found.into_iter().rev() {
            out.replace_range(at..at + name.len(), placeholder);
        }
    }
    out
}

fn redact_value(value: &mut Value, local: &Local) {
    match value {
        Value::String(text) => *text = redact_text(text, local),
        Value::Array(items) => items.iter_mut().for_each(|item| redact_value(item, local)),
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                let lower = key.to_ascii_lowercase();
                let held = !item.is_null() && !item.is_number() && !item.is_boolean();
                if held && SECRET_KEYS.iter().any(|secret| lower.contains(secret)) {
                    *item = "<SECRET>".into();
                } else if held
                    && let Some((_, placeholder)) =
                        REPLACED_KEYS.iter().find(|(name, _)| lower == *name)
                {
                    *item = (*placeholder).into();
                } else {
                    redact_value(item, local);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// What is still there that must not be.
pub fn findings(text: &str, local: &Local) -> BTreeSet<&'static str> {
    let mut found = BTreeSet::new();
    if ["/home/", "/root/", "/run/user/", "/tmp/"]
        .iter()
        .any(|prefix| text.contains(prefix))
    {
        found.insert("private path");
    }
    if words(text, &local.user).next().is_some() {
        found.insert("account name");
    }
    if words(text, &local.host).next().is_some() {
        found.insert("host name");
    }
    if !emails(text).is_empty() {
        found.insert("email address");
    }
    if !steam_ids(text).is_empty() {
        found.insert("Steam account number");
    }
    found
}

fn redacted(name: &str, bytes: &[u8], local: &Local) -> Option<Vec<u8>> {
    if name.ends_with(".json") {
        let mut value: Value = serde_json::from_slice(bytes).ok()?;
        redact_value(&mut value, local);
        serde_json::to_vec_pretty(&value).ok()
    } else {
        Some(redact_text(std::str::from_utf8(bytes).ok()?, local).into_bytes())
    }
}

/// The files of the copy, or what refuses it. The bundle's own manifest names the unredacted digests and is not
/// copied: the copy has its own.
pub fn build(
    files: &[(&'static str, Vec<u8>)],
    local: &Local,
) -> Result<Vec<(String, Vec<u8>)>, Value> {
    let mut out = Vec::new();
    let mut refused = Vec::new();
    for (name, bytes) in files
        .iter()
        .filter(|(name, _)| *name != "manifest-and-hashes.txt")
    {
        let Some(copy) = redacted(name, bytes, local) else {
            refused.push(json!({ "file": name, "found": ["unreadable content"] }));
            continue;
        };
        let found = findings(&String::from_utf8_lossy(&copy), local);
        if found.is_empty() {
            out.push(((*name).to_owned(), copy));
        } else {
            refused.push(json!({ "file": name, "found": found }));
        }
    }
    if !refused.is_empty() {
        return Err(json!({ "refused": refused }));
    }
    let sums: String = out
        .iter()
        .map(|(name, bytes)| format!("{}  {name}\n", stutter_core::hash::sha256_hex(bytes)))
        .collect();
    let index = json!({
        "schema": 1,
        "files": out.iter().map(|(name, _)| name).collect::<Vec<_>>(),
        "placeholders": ["<HOME>", "<RUNTIME>", "<TMP>", "<USER>", "<HOST>", "<EMAIL>", "<STEAMID>", "<BOOT>",
                         "<SESSION>", "<COMMAND>", "<SECRET>"],
        "private": "not for publication without a further review",
    });
    out.push((
        INDEX.to_owned(),
        serde_json::to_vec_pretty(&index).unwrap_or_default(),
    ));
    out.push((SUMS.to_owned(), sums.into_bytes()));
    Ok(out)
}

/// Whether a written copy is what its own sums say and still holds nothing it must not.
pub fn verify(copy: &File, uid: u32, local: &Local) -> anyhow::Result<()> {
    let sums = String::from_utf8(read_private(copy, SUMS, uid)?)?;
    anyhow::ensure!(!sums.is_empty(), "the copy lists no files");
    for line in sums.lines() {
        let (digest, name) = line
            .split_once("  ")
            .ok_or_else(|| anyhow::anyhow!("invalid sums line"))?;
        let bytes = read_private(copy, name, uid)?;
        anyhow::ensure!(
            stutter_core::hash::sha256_hex(&bytes) == digest,
            "{name} is not what the sums record"
        );
        anyhow::ensure!(
            findings(&String::from_utf8_lossy(&bytes), local).is_empty(),
            "{name} holds something a redacted copy must not"
        );
    }
    Ok(())
}

fn write(
    dir: &File,
    bundle: &str,
    files: &[(&'static str, Vec<u8>)],
    local: &Local,
) -> anyhow::Result<()> {
    let name = bundle.replacen("bundle-", "export-", 1);
    match crate::syscall::mkdir_private_at(dir.as_fd(), &name) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let copy = File::from(crate::syscall::openat_dir_nofollow(dir.as_fd(), &name)?);
    let (written, refused) = match build(files, local) {
        Ok(written) => (written, false),
        Err(why) => (
            vec![(REFUSED.to_owned(), serde_json::to_vec_pretty(&why)?)],
            true,
        ),
    };
    for (file, bytes) in &written {
        if let Err(error) = write_new(&copy, file, bytes) {
            let exists = error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists);
            anyhow::ensure!(exists, "{error:#}");
        }
    }
    anyhow::ensure!(
        !refused,
        "the redacted copy was refused; see {name}/{REFUSED}"
    );
    verify(&copy, crate::syscall::geteuid(), local)
}

/// Write the copy beside the bundle, handing the bundle's name back. A copy that cannot be made safely does not undo
/// the private bundle: it is logged, and its refusal is on disk.
pub(in super::super::super) fn beside(
    dir: &File,
    files: &[(&'static str, Vec<u8>)],
    bundle: String,
) -> String {
    if let Err(error) = write(dir, &bundle, files, &Local::here()) {
        log::warn!("redacted export not made: {error:#}");
    }
    bundle
}

#[cfg(test)]
#[path = "final_bundle_export_tests.rs"]
mod tests;
