//! The player's own data, which a research campaign must leave exactly as it found it (PLAN section
//! 6.1: never delete or change the player's saves, prefix or cloud state; G2: "original data
//! intact"). The study runs in private prefixes, so nothing here should ever change; this is the
//! independent check that nothing did. Before any launch the campaign records a read-only fingerprint
//! of the Cyberpunk save and settings directories in the player's prefix, the prefix itself, and the Steam Cloud copy under each
//! account's `userdata`; verification takes the fingerprint again and compares. It reads and hashes,
//! never writes outside the study directory, and does not follow symbolic links.
//!
//! The fingerprint is a content hash, not a timestamp comparison, so a touched-but-identical file is
//! not a change and a rewritten file with the same size is. A tree too large to hash is an error, not a
//! partial fingerprint: an unverifiable state is never reported as unchanged.

use std::{
    collections::BTreeMap,
    os::{fd::AsRawFd as _, unix::fs::OpenOptionsExt as _},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::report_store::{read_private, write_new};

const APP_ID: u32 = 1_091_500;
/// More entries than this under one root is not a save directory.
const MAX_ENTRIES: usize = 50_000;
/// Deeper than this is not a save directory either, and each level holds one descriptor open.
const MAX_DEPTH: usize = 64;
/// A single file larger than this is not hashed (saves are a few megabytes).
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// The most bytes hashed across all roots.
const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootPrint {
    /// A stable label for the root (`saves`, or a numbered cloud account), never a private path or anything
    /// derived from the account number.
    pub label: String,
    pub present: bool,
    pub entries: u64,
    pub bytes: u64,
    /// SHA-256 over every entry's relative path, kind, size and content hash, in path order.
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub schema: u32,
    pub roots: Vec<RootPrint>,
}

/// The player's own Wine prefix for the game, in the library that holds it.
fn player_prefix(game_steamapps: &Path) -> PathBuf {
    game_steamapps.join("compatdata").join(APP_ID.to_string())
}

/// Which prefix directory the player has and which Proton last stamped it. A prefix replaced, recreated or run under
/// another build is a change even when the files fingerprinted inside it are the same.
fn prefix_print(primary_steamapps: &Path) -> Result<RootPrint, &'static str> {
    use std::os::unix::fs::MetadataExt as _;
    let uid = crate::syscall::geteuid();
    let libraries = super::steam_inventory::discover_steam_libraries(primary_steamapps, uid)
        .map_err(|_| "ProtectedStateUnreadable")?;
    let (game_steamapps, _) =
        super::steam_inventory::discover_cyberpunk_installation(&libraries, uid)
            .map_err(|_| "ProtectedStateUnreadable")?;
    let prefix = player_prefix(&game_steamapps);
    let identity = match std::fs::symlink_metadata(&prefix) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err("ProtectedStateUnreadable"),
        Ok(meta) if meta.is_dir() => {
            let stamp = match super::confined_read::open_regular(&prefix, "version") {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                _ => stutter_core::hash::sha256_hex(
                    &super::confined_read::read_regular(&prefix, "version", 4096)
                        .map_err(|_| "ProtectedStateUnreadable")?,
                ),
            };
            Some(format!("{}:{}:{stamp}", meta.dev(), meta.ino()))
        }
        Ok(_) => return Err("ProtectedStateUnreadable"),
    };
    Ok(RootPrint {
        label: "prefix".to_owned(),
        present: identity.is_some(),
        entries: u64::from(identity.is_some()),
        bytes: 0,
        sha256: stutter_core::hash::sha256_hex(identity.unwrap_or_default().as_bytes()),
    })
}

/// Discover the actual game library independently from the primary client's userdata directory.
fn roots(primary_steamapps: &Path) -> Result<Vec<(String, PathBuf)>, &'static str> {
    let uid = crate::syscall::geteuid();
    let libraries = super::steam_inventory::discover_steam_libraries(primary_steamapps, uid)
        .map_err(|_| "ProtectedStateUnreadable")?;
    let (game_steamapps, _) =
        super::steam_inventory::discover_cyberpunk_installation(&libraries, uid)
            .map_err(|_| "ProtectedStateUnreadable")?;
    let user = player_prefix(&game_steamapps).join("pfx/drive_c/users/steamuser");
    let mut roots = vec![
        (
            "saves".to_owned(),
            user.join("Saved Games/CD Projekt Red/Cyberpunk 2077"),
        ),
        (
            "settings".to_owned(),
            user.join("AppData/Local/CD Projekt Red/Cyberpunk 2077"),
        ),
    ];
    let userdata = primary_steamapps
        .parent()
        .ok_or("ProtectedStateUnreadable")?
        .join("userdata");
    let meta = std::fs::symlink_metadata(&userdata).map_err(|_| "ProtectedStateUnreadable")?;
    if !meta.is_dir() {
        return Err("ProtectedStateUnreadable");
    }
    crate::syscall::open_dir_no_symlinks(&userdata).map_err(|_| "ProtectedStateUnreadable")?;
    let accounts = std::fs::read_dir(&userdata)
        .map_err(|_| "ProtectedStateUnreadable")?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "ProtectedStateUnreadable")?;
    let mut ids = Vec::new();
    for account in accounts {
        let id = account
            .file_name()
            .into_string()
            .map_err(|_| "ProtectedStateUnreadable")?;
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if !std::fs::symlink_metadata(account.path())
            .map_err(|_| "ProtectedStateUnreadable")?
            .is_dir()
        {
            return Err("ProtectedStateUnreadable");
        }
        ids.push(id);
    }
    ids.sort();
    // The label is only the account's place in sorted order. A digest of a 32-bit account number can be
    // reversed by trying them all, so no record kept with a campaign may carry one.
    for (index, id) in ids.into_iter().enumerate() {
        roots.push((
            format!("cloud-{index}"),
            userdata.join(&id).join(APP_ID.to_string()).join("remote"),
        ));
        // The client's own record of what the cloud holds for the game.
        roots.push((
            format!("{CLOUD_CACHE}{index}"),
            userdata
                .join(&id)
                .join(APP_ID.to_string())
                .join("remotecache.vdf"),
        ));
    }
    Ok(roots)
}

const CLOUD_CACHE: &str = "cloud-cache-";

fn file_print(
    label: String,
    path: &Path,
    size: u64,
    budget: &mut u64,
) -> Result<RootPrint, &'static str> {
    if size > MAX_FILE_BYTES || size > *budget {
        return Err("ProtectedStateTooLarge");
    }
    *budget -= size;
    let content =
        crate::bounded_file::read_bounded(path, size).map_err(|_| "ProtectedStateUnreadable")?;
    if content.len() as u64 != size {
        return Err("ProtectedStateUnreadable");
    }
    Ok(RootPrint {
        label,
        present: true,
        entries: 1,
        bytes: size,
        sha256: stutter_core::hash::sha256_hex(&content),
    })
}

/// Walk a root, adding one line per entry to the digest. Links are recorded by their target text and
/// never followed. Every name is resolved against the open directory, so a directory replaced by a
/// link while the walk runs cannot send it elsewhere.
fn walk(
    dir: &std::fs::File,
    relative: &str,
    depth: usize,
    lines: &mut BTreeMap<String, String>,
    bytes: &mut u64,
    budget: &mut u64,
) -> Result<(), &'static str> {
    if depth > MAX_DEPTH {
        return Err("ProtectedStateTooLarge");
    }
    let base = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
    let mut names = Vec::new();
    for entry in std::fs::read_dir(&base).map_err(|_| "ProtectedStateUnreadable")? {
        if names.len() >= MAX_ENTRIES {
            return Err("ProtectedStateTooLarge");
        }
        names.push(entry.map_err(|_| "ProtectedStateUnreadable")?.file_name());
    }
    names.sort();
    for file_name in names {
        if lines.len() >= MAX_ENTRIES {
            return Err("ProtectedStateTooLarge");
        }
        let name = exact_name(&file_name);
        let path = base.join(&file_name);
        let relative = if relative.is_empty() {
            name
        } else {
            format!("{relative}/{name}")
        };
        let meta = std::fs::symlink_metadata(&path).map_err(|_| "ProtectedStateUnreadable")?;
        let kind = meta.file_type();
        if kind.is_symlink() {
            let target = std::fs::read_link(&path).map_err(|_| "ProtectedStateUnreadable")?;
            lines.insert(relative, format!("L:{}", exact_name(target.as_os_str())));
        } else if kind.is_dir() {
            lines.insert(relative.clone(), "D".to_owned());
            let child = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(&path)
                .map_err(|_| "ProtectedStateUnreadable")?;
            walk(&child, &relative, depth + 1, lines, bytes, budget)?;
        } else if kind.is_file() {
            if meta.len() > MAX_FILE_BYTES || meta.len() > *budget {
                return Err("ProtectedStateTooLarge");
            }
            *budget -= meta.len();
            *bytes += meta.len();
            // Not through a link or a pipe swapped in since the check above, and never past that size.
            let content = crate::bounded_file::read_bounded(&path, meta.len())
                .map_err(|_| "ProtectedStateUnreadable")?;
            // The file changed size while it was read: not a stable state to fingerprint.
            if content.len() as u64 != meta.len() {
                return Err("ProtectedStateUnreadable");
            }
            lines.insert(
                relative,
                format!(
                    "F:{}:{}",
                    meta.len(),
                    stutter_core::hash::sha256_hex(&content)
                ),
            );
        } else {
            lines.insert(relative, "O".to_owned());
        }
    }
    Ok(())
}

/// Fingerprint the protected directories under `steamapps`, read-only.
pub fn capture(steamapps: &Path) -> Result<Snapshot, &'static str> {
    let mut budget = MAX_TOTAL_BYTES;
    let mut prints = Vec::new();
    for (label, root) in roots(steamapps)? {
        match std::fs::symlink_metadata(&root) {
            // A root that is absent is part of the state: its appearance later is a change.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => prints.push(RootPrint {
                label,
                present: false,
                entries: 0,
                bytes: 0,
                sha256: stutter_core::hash::sha256_hex(b"absent"),
            }),
            Err(_) => return Err("ProtectedStateUnreadable"),
            Ok(meta) if meta.is_dir() => {
                let opened = crate::syscall::open_dir_no_symlinks(&root)
                    .map_err(|_| "ProtectedStateUnreadable")?;
                let (mut lines, mut bytes) = (BTreeMap::new(), 0u64);
                walk(
                    &std::fs::File::from(opened),
                    "",
                    0,
                    &mut lines,
                    &mut bytes,
                    &mut budget,
                )?;
                let text: String = lines
                    .iter()
                    .map(|(path, line)| format!("{path}\0{line}\n"))
                    .collect();
                prints.push(RootPrint {
                    label,
                    present: true,
                    entries: lines.len() as u64,
                    bytes,
                    sha256: stutter_core::hash::sha256_hex(text.as_bytes()),
                });
            }
            Ok(meta) if meta.is_file() && label.starts_with(CLOUD_CACHE) => {
                prints.push(file_print(label, &root, meta.len(), &mut budget)?);
            }
            // Anything else that is not a directory (a link, say) is not what is expected there.
            Ok(_) => return Err("ProtectedStateUnreadable"),
        }
    }
    prints.push(prefix_print(steamapps)?);
    Ok(Snapshot {
        schema: 1,
        roots: prints,
    })
}

/// Whether `after` is the same protected state as `before`, naming the first root that differs.
pub fn compare(before: &Snapshot, after: &Snapshot) -> Result<(), &'static str> {
    if before.schema != 1 || after.schema != 1 {
        return Err("ProtectedStateSchemaUnsupported");
    }
    if before.roots != after.roots {
        return Err("ProtectedStateChanged");
    }
    Ok(())
}

/// Record the fingerprint before any launch, beside the study. An existing record is kept (a restarted
/// campaign must compare with the state it first saw, not with a later one); one that cannot be made
/// is an error, so nothing launches over data that was never fingerprinted.
pub fn record_baseline(
    steamapps: &Path,
    study_dir: &std::fs::File,
    uid: u32,
    campaign: &str,
) -> anyhow::Result<()> {
    let file = super::report_store::baseline_name("protected-state", campaign)?;
    match read_private(study_dir, &file, uid) {
        Ok(bytes) => {
            serde_json::from_slice::<Snapshot>(&bytes)?;
            return Ok(());
        }
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_none_or(|io| io.kind() != std::io::ErrorKind::NotFound) =>
        {
            return Err(error);
        }
        Err(_) => {}
    }
    let snapshot = capture(steamapps).map_err(|reason| anyhow::anyhow!(reason))?;
    write_new(study_dir, &file, &serde_json::to_vec_pretty(&snapshot)?)
}

/// Seal, once and write-once, that the protected state was unchanged when the campaign was evaluated: a later change
/// to the player's saves cannot then rewrite what the campaign itself did. Nothing is sealed unless the state is
/// unchanged right now. The seal carries both fingerprints (privacy-safe digests, never contents), the baseline's own
/// digest and the campaign, so a later verifier recomputes the comparison from the seal and the baseline it names.
pub fn seal_unchanged(
    steamapps: &Path,
    study_dir: &std::fs::File,
    uid: u32,
    campaign: &str,
    now: u64,
) -> Result<(), &'static str> {
    let baseline_file = super::report_store::baseline_name("protected-state", campaign)
        .map_err(|_| "CampaignIdentityInvalid")?;
    let baseline_bytes =
        read_private(study_dir, &baseline_file, uid).map_err(|_| "ProtectedStateNotRecorded")?;
    let before: Snapshot =
        serde_json::from_slice(&baseline_bytes).map_err(|_| "ProtectedStateNotRecorded")?;
    let after = capture(steamapps)?;
    compare(&before, &after)?;
    let file = super::report_store::baseline_name("protected-state-final", campaign)
        .map_err(|_| "CampaignIdentityInvalid")?;
    let record = serde_json::json!({
        "schema": 2,
        "unchanged": true,
        "sealed_unix": now,
        "campaign": campaign,
        "baseline_sha256": stutter_core::hash::sha256_hex(&baseline_bytes),
        "final": after,
    });
    match write_new(
        study_dir,
        &file,
        &serde_json::to_vec_pretty(&record).map_err(|_| "ProtectedStateSealFailed")?,
    ) {
        Ok(()) => Ok(()),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
        {
            // A retry finds the seal already there: it stands only if it is a well-formed unchanged-state seal, never
            // because a file of that name exists.
            sealed(study_dir, uid, campaign).map_err(|_| "ProtectedStateSealMalformed")
        }
        Err(_) => Err("ProtectedStateSealFailed"),
    }
}

/// SHA-256 of the sealed record, which the preterminal decision binds; `None` when nothing is sealed.
pub fn seal_digest(study_dir: &std::fs::File, uid: u32, campaign: &str) -> Option<String> {
    let file = super::report_store::baseline_name("protected-state-final", campaign).ok()?;
    let bytes = read_private(study_dir, &file, uid).ok()?;
    Some(stutter_core::hash::sha256_hex(&bytes))
}

/// Whether the unchanged protected state was sealed at finalization (`seal_unchanged`), whatever the saves look
/// like now. A current seal is replayed: it must name this campaign and the baseline on record by its digest, and its
/// own final fingerprint must compare equal to that baseline, so a boolean alone, a substituted fingerprint or another
/// campaign's seal is refused. A seal written before the fingerprints were carried (schema 1) remains readable as a
/// historical seal but cannot be replayed.
pub fn sealed(study_dir: &std::fs::File, uid: u32, campaign: &str) -> Result<(), &'static str> {
    const REFUSED: &str = "ProtectedStateNotSealedAtFinalization";
    let file = super::report_store::baseline_name("protected-state-final", campaign)
        .map_err(|_| "CampaignIdentityInvalid")?;
    let value: serde_json::Value = read_private(study_dir, &file, uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(REFUSED)?;
    if value["unchanged"] != true {
        return Err(REFUSED);
    }
    match value["schema"].as_u64() {
        Some(1) => Ok(()),
        Some(2) => {
            let baseline_file = super::report_store::baseline_name("protected-state", campaign)
                .map_err(|_| "CampaignIdentityInvalid")?;
            let baseline_bytes =
                read_private(study_dir, &baseline_file, uid).map_err(|_| REFUSED)?;
            let before: Snapshot = serde_json::from_slice(&baseline_bytes).map_err(|_| REFUSED)?;
            let after: Snapshot =
                serde_json::from_value(value["final"].clone()).map_err(|_| REFUSED)?;
            let bound = value["campaign"] == campaign
                && value["baseline_sha256"] == stutter_core::hash::sha256_hex(&baseline_bytes)
                && value["sealed_unix"].is_u64();
            (bound && compare(&before, &after).is_ok())
                .then_some(())
                .ok_or(REFUSED)
        }
        _ => Err(REFUSED),
    }
}

/// The protected state now against the baseline recorded before the campaign: `Ok` when unchanged, the
/// typed reason otherwise (`ProtectedStateNotRecorded` when no baseline exists).
pub fn status(
    steamapps: &Path,
    study_dir: &std::fs::File,
    uid: u32,
    campaign: &str,
) -> Result<(), &'static str> {
    let file = super::report_store::baseline_name("protected-state", campaign)
        .map_err(|_| "CampaignIdentityInvalid")?;
    let before: Snapshot = read_private(study_dir, &file, uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or("ProtectedStateNotRecorded")?;
    compare(&before, &capture(steamapps)?)
}

/// A name as text that no other name maps to: one that is not UTF-8 is spelled by its bytes behind a NUL, which no
/// file name can contain.
fn exact_name(name: &std::ffi::OsStr) -> String {
    use std::os::unix::ffi::OsStrExt;
    name.to_str().map_or_else(
        || {
            name.as_bytes()
                .iter()
                .fold(String::from("\0"), |out, byte| format!("{out}{byte:02x}"))
        },
        str::to_owned,
    )
}

#[cfg(test)]
#[path = "protected_state_tests.rs"]
pub(in crate::autotune::research) mod tests;
