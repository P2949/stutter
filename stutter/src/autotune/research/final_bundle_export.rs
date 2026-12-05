//! The private redacted copy of a final bundle (PLAN 5, report gate): the same files with local paths, names, boot and
//! session identities, command lines, account numbers and secret-named values replaced, each file's digest listed, and
//! a scan of the result. Digests, versions and Nix store paths are provenance and are kept. Anything the scan still
//! finds refuses the copy: only the refusal is written then, naming the files and what kind of thing was found, never
//! the content.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    os::fd::AsFd,
};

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

pub(super) fn redact_value(value: &mut Value, local: &Local) {
    match value {
        Value::String(text) => *text = redact_text(text, local),
        Value::Array(items) => items.iter_mut().for_each(|item| redact_value(item, local)),
        Value::Object(map) => {
            // Action receipts contain private thread-ID maps and process identity tuples. The redacted
            // projection retains the number of threads and the presence of the identity while removing
            // raw kernel identifiers. Exited thread IDs are similarly replaced in place.
            if let Some(count) = map
                .get("tasks")
                .and_then(Value::as_object)
                .map(serde_json::Map::len)
            {
                map.insert("tasks".to_owned(), json!({ "count": count }));
            }
            if let Some(Value::Array(identity)) = map.get_mut("identity") {
                for id in identity {
                    if id.is_number() {
                        *id = "<ID>".into();
                    }
                }
            }
            if let Some(Value::Array(exited)) = map.get_mut("exited") {
                for id in exited {
                    if id.is_number() {
                        *id = "<ID>".into();
                    }
                }
            }
            for (key, item) in map.iter_mut() {
                let lower = key.to_ascii_lowercase();
                if lower == "controller_reason" && item.is_string() {
                    *item = "ControllerReported".into();
                    continue;
                }
                if lower == "controller_evidence"
                    && let Some(evidence) = item.as_object()
                {
                    let parsed = serde_json::from_value::<
                        crate::autotune::objective::ObjectiveEvidence,
                    >(Value::Object(evidence.clone()));
                    if let Ok(evidence) = parsed {
                        let (outcome, magnitude) = match evidence.decision.outcome {
                            crate::autotune::objective::decision::ObjectiveOutcome::Improved {
                                improvement_percent,
                            } => ("improved", Some(improvement_percent)),
                            crate::autotune::objective::decision::ObjectiveOutcome::Regressed {
                                regression_percent,
                            } => ("regressed", Some(regression_percent)),
                            crate::autotune::objective::decision::ObjectiveOutcome::Inconclusive { .. } => {
                                ("inconclusive", None)
                            }
                            crate::autotune::objective::decision::ObjectiveOutcome::Invalid { .. } => {
                                ("invalid", None)
                            }
                        };
                        let mut projection = serde_json::Map::new();
                        projection.insert(
                            "objective".into(),
                            serde_json::to_value(evidence.objective).unwrap_or(Value::Null),
                        );
                        projection.insert("outcome".into(), outcome.into());
                        projection.insert("replays".into(), evidence.replays().into());
                        if let Some(magnitude) = magnitude {
                            projection.insert("magnitude_percent".into(), json!(magnitude));
                        }
                        *item = Value::Object(projection);
                        continue;
                    }
                }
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

/// Bind the advanced-case campaign index to the independently projected study summaries and detailed child reports.
/// The per-file schemas establish that each field is well-typed; this join establishes that they describe the same
/// feature study, result, and Proton build.
fn advanced_cases_match_children(capability: &Value, comparison: &Value) -> bool {
    let Some(summaries) = capability.get("child_studies").and_then(Value::as_array) else {
        return false;
    };
    let Some(children) = comparison
        .pointer("/child_reports")
        .and_then(Value::as_array)
    else {
        return false;
    };
    let Some(rows) = capability
        .pointer("/advanced_cases_3_2/rows")
        .and_then(Value::as_array)
    else {
        return false;
    };
    rows.iter().all(|row| {
        row.get("campaign_studies")
            .and_then(Value::as_array)
            .is_some_and(|studies| {
                studies.iter().all(|study| {
                    let Some(digest) = study.get("study_sha256").and_then(Value::as_str) else {
                        return false;
                    };
                    let matching: Vec<_> = summaries
                        .iter()
                        .filter(|summary| summary["study_sha256"] == digest)
                        .collect();
                    if matching.len() != 1
                        || matching[0]["stage"] != "feature"
                        || matching[0]["result"] != study["result"]
                    {
                        return false;
                    }
                    let detailed: Vec<_> = children
                        .iter()
                        .filter(|child| {
                            child["study"].as_str().is_some_and(|prefix| {
                                prefix.len() == 16 && digest.get(..16) == Some(prefix)
                            })
                        })
                        .collect();
                    if detailed.len() > 1 {
                        return false;
                    }
                    let Some(child) = detailed.first() else {
                        return study["build"].is_null();
                    };
                    if child["stage"] != "feature" || child["study_result"] != study["result"] {
                        return false;
                    }
                    let build = child.pointer("/report/control");
                    match build.and_then(Value::as_str) {
                        Some(source) => study["build"] == source,
                        None => study["build"].is_null(),
                    }
                })
            })
    })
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
            && found.is_empty()
            && !schema_holds_with_local(name, &copy, local)
        {
            found.insert("a field with an invalid type or shape");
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

fn complete_files<'a>(names: impl IntoIterator<Item = &'a str>) -> bool {
    let mut remaining = BTreeSet::from(super::allowlist::FILES);
    names.into_iter().all(|name| remaining.remove(name)) && remaining.is_empty()
}

/// Whether a written copy is exactly the files its sums and index list, each what the sums say and holding nothing it
/// must not. A missing, extra or stale file refuses it.
pub fn verify(copy: &File, uid: u32, local: &Local) -> anyhow::Result<()> {
    let sums = String::from_utf8(read_private(copy, SUMS, uid)?)?;
    anyhow::ensure!(!sums.is_empty(), "the copy lists no files");
    let index: Value = serde_json::from_slice(&read_private(copy, INDEX, uid)?)?;
    let listed: Vec<&str> = index["files"]
        .as_array()
        .and_then(|names| names.iter().map(Value::as_str).collect())
        .ok_or_else(|| anyhow::anyhow!("invalid redacted file index"))?;
    anyhow::ensure!(
        index["schema"] == 1 && complete_files(listed),
        "the redacted index does not name each required file exactly once"
    );
    let summed: BTreeSet<String> = sums
        .lines()
        .filter_map(|line| line.split_once("  ").map(|(_, name)| name.to_owned()))
        .collect();
    let mut expected = summed.clone();
    expected.extend([INDEX.to_owned(), SUMS.to_owned()]);
    anyhow::ensure!(
        sums.lines().count() == super::allowlist::FILES.len()
            && complete_files(summed.iter().map(String::as_str))
            && entries(copy)? == expected,
        "the copy does not hold exactly the required files"
    );
    let mut files = BTreeMap::new();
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
            super::allowlist::listed_file(name) && schema_holds_with_local(name, &bytes, local),
            "{name} is outside the schema of a redacted copy"
        );
        files.insert(name.to_owned(), bytes);
    }
    let capability: Value = serde_json::from_slice(&files["capability-matrix.json"])?;
    let comparison: Value = serde_json::from_slice(&files["proton-comparison.json"])?;
    anyhow::ensure!(
        advanced_cases_match_children(&capability, &comparison),
        "advanced-case studies do not match their child study summaries and reports"
    );
    Ok(())
}

/// Whether the JSON of a copy's file keeps to its own schema; a file that is not JSON has none to keep.
#[cfg(test)]
fn schema_holds(name: &str, bytes: &[u8]) -> bool {
    schema_holds_with_local(name, bytes, &Local::default())
}

fn schema_holds_with_local(name: &str, bytes: &[u8], local: &Local) -> bool {
    if !name.ends_with(".json") {
        return true;
    }
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    let keys = match (super::allowlist::schema_keys(name), &value) {
        (Some(keys), Value::Object(map)) => {
            map.keys().all(|key| keys.contains(&key.as_str()))
                && (name == "report.json" || keys.iter().all(|key| map.contains_key(*key)))
        }
        // A file with a fixed shape is an object: a number, a list or a string where it should be is not that file.
        (Some(_), _) => false,
        (None, _) => true,
    };
    let typed = name != "report.json" || super::allowlist::report_is_typed(&value);
    typed
        && keys
        && super::allowlist::values_are_listed(name, &value)
        && super::allowlist::typed_projection_holds_with_local(name, &value, local)
        && super::allowlist::keys_are_words(&value)
}

/// The named files of a redacted copy.
type Copy = Vec<(String, Vec<u8>)>;

/// The files the redacted copy will hold, or the one record of why there is none, and whether it is a refusal.
fn planned(files: &[(&'static str, Vec<u8>)], local: &Local) -> anyhow::Result<(Copy, bool)> {
    let redacted = build(files, local).and_then(|copy| {
        let payload = || {
            copy.iter()
                .filter(|(name, _)| name != INDEX && name != SUMS)
        };
        if !complete_files(payload().map(|(name, _)| name.as_str())) {
            return Err(json!({ "refused": [{"found": ["missing or repeated required files"]}] }));
        }
        if let Some((name, _)) =
            payload().find(|(name, bytes)| !schema_holds_with_local(name, bytes, local))
        {
            return Err(json!({ "refused": [{"file": name, "found": ["invalid file schema"]}] }));
        }
        let files: BTreeMap<&str, &[u8]> = payload()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        let capability: Value = serde_json::from_slice(files["capability-matrix.json"])
            .map_err(|_| json!({ "refused": [{"file": "capability-matrix.json", "found": ["invalid file schema"]}] }))?;
        let comparison: Value = serde_json::from_slice(files["proton-comparison.json"])
            .map_err(|_| json!({ "refused": [{"file": "proton-comparison.json", "found": ["invalid file schema"]}] }))?;
        if !advanced_cases_match_children(&capability, &comparison) {
            return Err(json!({ "refused": [{"file": "capability-matrix.json", "found": ["advanced-case study does not match child evidence"]}] }));
        }
        Ok(copy)
    });
    Ok(match redacted {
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
        "the redacted copy was refused. See {name}/{REFUSED}. {}",
        written
            .first()
            .map(|(_, bytes)| String::from_utf8_lossy(bytes))
            .unwrap_or_default()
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
