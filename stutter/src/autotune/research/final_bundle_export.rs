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

/// Keys whose numbers identify this machine's processes, users and sessions.
const NUMERIC_IDENTIFIERS: [&str; 14] = [
    "uid",
    "gid",
    "pid",
    "tid",
    "ppid",
    "start_ticks",
    "starttime_ticks",
    "helper_pid",
    "helper_start_ticks",
    "steam_pid",
    "steam_start_ticks",
    "webhelper_pid",
    "webhelper_start_ticks",
    "bystander_pid",
];

/// The local names that must not appear.
#[derive(Clone, Debug, Default)]
pub struct Local {
    pub user: String,
    pub host: String,
}

impl Local {
    pub(in super::super::super) fn here() -> Self {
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
pub(super) fn ends_path(c: char) -> bool {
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
                if item.is_number() && NUMERIC_IDENTIFIERS.iter().any(|name| lower == *name) {
                    *item = "<ID>".into();
                    continue;
                }
                // A number under a secret-named key is as secret as a string would be.
                let secret = SECRET_KEYS.iter().any(|secret| lower.contains(secret));
                if secret && item.is_number() {
                    *item = "<SECRET>".into();
                    continue;
                }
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
    if super::allowlist::parent_component(text) {
        found.insert("a path with a parent component");
    }
    if super::allowlist::unlisted_path(text) {
        found.insert("path outside the system roots");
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
        if !super::allowlist::listed_file(name) {
            refused.push(json!({ "file": name, "found": ["a file the bundle does not define"] }));
            continue;
        }
        let Some(copy) = redacted(name, bytes, local) else {
            refused.push(json!({ "file": name, "found": ["unreadable content"] }));
            continue;
        };
        let mut found = findings(&String::from_utf8_lossy(&copy), local);
        if let (Some(keys), Ok(Value::Object(map))) = (
            super::allowlist::schema_keys(name),
            serde_json::from_slice::<Value>(&copy),
        ) && map.keys().any(|key| !keys.contains(&key.as_str()))
        {
            found.insert("a key outside the file's schema");
        }
        if *name == "report.json"
            && serde_json::from_slice::<Value>(&copy)
                .is_ok_and(|value| !super::allowlist::report_is_typed(&value))
        {
            found.insert("a report that is not the typed campaign report");
        }
        if serde_json::from_slice::<Value>(&copy)
            .is_ok_and(|value| !super::allowlist::values_are_listed(name, &value))
        {
            found.insert("a value outside the file's schema");
        }
        if name.ends_with(".json")
            && serde_json::from_slice::<Value>(&copy)
                .is_ok_and(|value| !super::allowlist::keys_are_words(&value))
        {
            found.insert("a key that is not a schema word");
        }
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
                         "<SESSION>", "<COMMAND>", "<SECRET>", "<ID>"],
        "private": "not for publication without a further review",
    });
    out.push((
        INDEX.to_owned(),
        serde_json::to_vec_pretty(&index).unwrap_or_default(),
    ));
    out.push((SUMS.to_owned(), sums.into_bytes()));
    Ok(out)
}

/// The names a directory holds.
fn entries(dir: &File) -> anyhow::Result<BTreeSet<String>> {
    use std::os::fd::AsRawFd;
    std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))?
        .map(|entry| {
            entry?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("a name that is not text"))
        })
        .collect()
}

/// Whether a written copy is exactly the files its sums and index list, each what the sums say and holding nothing it
/// must not. A missing, extra or stale file refuses it.
pub fn verify(copy: &File, uid: u32, local: &Local) -> anyhow::Result<()> {
    let sums = String::from_utf8(read_private(copy, SUMS, uid)?)?;
    anyhow::ensure!(!sums.is_empty(), "the copy lists no files");
    let index: Value = serde_json::from_slice(&read_private(copy, INDEX, uid)?)?;
    let listed: BTreeSet<String> = index["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|name| name.as_str().map(str::to_owned))
        .collect();
    let summed: BTreeSet<String> = sums
        .lines()
        .filter_map(|line| line.split_once("  ").map(|(_, name)| name.to_owned()))
        .collect();
    let mut expected = summed.clone();
    expected.extend([INDEX.to_owned(), SUMS.to_owned()]);
    anyhow::ensure!(
        listed == summed && entries(copy)? == expected,
        "the copy does not hold exactly the files it lists"
    );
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
        // The schema is judged again on what is on disk, not only the hashes and the privacy scan: a file the bundle does not
        // define, a key or value outside its schema, or a key that is not a schema word is no redacted copy of this bundle.
        anyhow::ensure!(
            super::allowlist::listed_file(name) && schema_holds(name, &bytes),
            "{name} is outside the schema of a redacted copy"
        );
    }
    Ok(())
}

/// Whether the JSON of a copy's file keeps to its own schema; a file that is not JSON has none to keep.
fn schema_holds(name: &str, bytes: &[u8]) -> bool {
    if !name.ends_with(".json") {
        return true;
    }
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    let keys = match (super::allowlist::schema_keys(name), &value) {
        (Some(keys), Value::Object(map)) => map.keys().all(|key| keys.contains(&key.as_str())),
        _ => true,
    };
    let typed = name != "report.json" || super::allowlist::report_is_typed(&value);
    typed
        && keys
        && super::allowlist::values_are_listed(name, &value)
        && super::allowlist::keys_are_words(&value)
}

/// The named files of a redacted copy.
type Copy = Vec<(String, Vec<u8>)>;

/// The files the redacted copy will hold, or the one record of why there is none, and whether it is a refusal.
fn planned(files: &[(&'static str, Vec<u8>)], local: &Local) -> anyhow::Result<(Copy, bool)> {
    Ok(match build(files, local) {
        Ok(written) => (written, false),
        Err(why) => (
            vec![(REFUSED.to_owned(), serde_json::to_vec_pretty(&why)?)],
            true,
        ),
    })
}

/// What the copy beside `bundle` will add to the evidence directory: nothing if it is already published, otherwise the exact
/// size of the files it will hold (or of its refusal), which staging then renames into place and so does not double.
pub(in super::super::super) fn unwritten_bytes(
    dir: &File,
    files: &[(&'static str, Vec<u8>)],
    bundle: &str,
) -> anyhow::Result<u64> {
    use std::os::fd::AsFd;
    let name = bundle.replacen("bundle-", "export-", 1);
    if crate::syscall::openat_dir_nofollow(dir.as_fd(), &name).is_ok() {
        return Ok(0);
    }
    let (written, _) = planned(files, &Local::here())?;
    Ok(written.iter().map(|(_, bytes)| bytes.len() as u64).sum())
}

fn write(
    dir: &File,
    bundle: &str,
    files: &[(&'static str, Vec<u8>)],
    local: &Local,
) -> anyhow::Result<()> {
    use std::os::fd::AsRawFd;
    let name = bundle.replacen("bundle-", "export-", 1);
    let (written, refused) = planned(files, local)?;
    let uid = crate::syscall::geteuid();
    // Published whole or not at all: written and checked under a name of its own, then renamed into place.
    let published = crate::syscall::openat_dir_nofollow(dir.as_fd(), &name)
        .map(File::from)
        .ok();
    if let Some(copy) = published {
        // An earlier publication stands only if it is exactly this one.
        anyhow::ensure!(
            entries(&copy)? == written.iter().map(|(file, _)| file.clone()).collect()
                && written
                    .iter()
                    .all(|(file, bytes)| read_private(&copy, file, uid)
                        .is_ok_and(|found| found == *bytes)),
            "an earlier copy at {name} is not this one"
        );
    } else {
        let staging = format!("{name}.partial-{}", std::process::id());
        crate::syscall::mkdir_private_at(dir.as_fd(), &staging)?;
        let copy = File::from(crate::syscall::openat_dir_nofollow(dir.as_fd(), &staging)?);
        let outcome = written
            .iter()
            .try_for_each(|(file, bytes)| write_new(&copy, file, bytes))
            .and_then(|()| {
                if refused {
                    Ok(())
                } else {
                    verify(&copy, uid, local)
                }
            })
            .and_then(|()| {
                let base = format!("/proc/self/fd/{}", dir.as_raw_fd());
                std::fs::rename(format!("{base}/{staging}"), format!("{base}/{name}"))
                    .map_err(anyhow::Error::from)
            });
        if outcome.is_err() {
            let _ = std::fs::remove_dir_all(format!("/proc/self/fd/{}/{staging}", dir.as_raw_fd()));
        }
        outcome?;
        dir.sync_all()?;
    }
    anyhow::ensure!(
        !refused,
        "the redacted copy was refused; see {name}/{REFUSED}"
    );
    Ok(())
}

/// Write the copy beside the bundle, handing the bundle's name back. A copy that cannot be made safely does not undo
/// the private bundle (its refusal is on disk), but it is no success either: the typed failure is returned for the response
/// to carry, so a bundle without its redacted copy is not a final one.
pub(in super::super::super) fn beside(
    dir: &File,
    files: &[(&'static str, Vec<u8>)],
    bundle: String,
) -> anyhow::Result<String> {
    write(dir, &bundle, files, &Local::here())
        .map_err(|error| anyhow::anyhow!("RedactedExportNotMade: {error:#}"))?;
    Ok(bundle)
}

#[cfg(test)]
#[path = "final_bundle_export_tests.rs"]
mod tests;
