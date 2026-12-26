//! Explicit retirement of a settled terminal campaign (Audit 29 section 2).
//!
//! The resident controller admits one campaign per controller state and the lease directory must be empty. Nothing in the
//! approved runbook moves a settled campaign out of the way, and doing it by hand is exactly what the ownership fence exists to
//! prevent. Retirement is the one sanctioned way: under the directory's own exclusive lock, with the lease independently
//! re-verified as a terminal, intact chain, the whole directory is renamed (atomically, never replacing anything) to a sibling
//! `<name>.retired-<intent digest>` and an empty private directory is put in its place. Nothing is copied, rewritten or deleted,
//! so the original lease, history and evidence stay exactly as they were and can be re-inspected there. The verdict is not
//! judged here: a partial or blocked scientific outcome is a legitimate terminal state, and retiring it is not a pass.

use std::{
    fs::File,
    os::{fd::AsFd, unix::fs::MetadataExt},
    path::Path,
};

use anyhow::Context;

#[path = "campaign_retire_txn.rs"]
mod txn;

const RETIRED: &str = ".retired-";
const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 16;

fn parts(campaign_dir: &Path) -> anyhow::Result<(&Path, &str)> {
    let parent = campaign_dir
        .parent()
        .ok_or_else(|| anyhow::anyhow!("the campaign directory has no parent"))?;
    let name = campaign_dir
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("the campaign directory has no usable name"))?;
    Ok((parent, name))
}

fn retired_name(name: &str, digest: &str) -> String {
    format!("{name}{RETIRED}{digest}")
}

fn sync_dir(dir: &File) -> anyhow::Result<()> {
    dir.sync_all()
        .context("syncing the campaign's parent directory")
}

/// Whether a campaign with this intent digest has already been retired next to `campaign_dir`. A retired intent is never admitted
/// again: re-admission needs a distinct, separately authorized intent. Only a clean "not found" means it was not retired; any
/// other answer is an error, because an archive that cannot be looked up must not be mistaken for none.
pub fn is_retired(campaign_dir: &Path, digest: &str) -> anyhow::Result<bool> {
    let (parent, name) = parts(campaign_dir)?;
    match std::fs::symlink_metadata(parent.join(retired_name(name, digest))) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("looking up the retirement archive"),
    }
}

/// Every entry below `dir` is a private-enough regular file or directory of `uid`: no link, no special file, no foreign owner.
fn tree_is_plain(dir: &Path, uid: u32, depth: usize, seen: &mut usize) -> anyhow::Result<()> {
    anyhow::ensure!(depth <= MAX_DEPTH, "the campaign tree is too deep");
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        *seen += 1;
        anyhow::ensure!(*seen <= MAX_ENTRIES, "the campaign tree is too large");
        let meta = std::fs::symlink_metadata(entry.path())?;
        anyhow::ensure!(
            meta.uid() == uid && (meta.is_file() || meta.is_dir()),
            "the campaign tree holds a link, a special file or a foreign entry"
        );
        if meta.is_dir() {
            tree_is_plain(&entry.path(), uid, depth + 1, seen)?;
        }
    }
    Ok(())
}

fn settled(dir: &Path, uid: u32) -> anyhow::Result<super::LeaseInspection> {
    let inspection = super::inspect(dir, uid)?;
    anyhow::ensure!(
        inspection.terminal
            && inspection.chain_valid
            && inspection.transitions_valid
            && inspection.header_matches_intent
            && inspection.fault_obligations_valid,
        "RetirementNeedsAnIntactTerminalLease"
    );
    Ok(inspection)
}

/// What a retirement re-proves at the same path before and after the lock, and once more on the kept copy.
#[derive(PartialEq, Eq)]
struct Proved {
    kind: txn::Kind,
    intent_sha256: String,
    events: u32,
    final_phase: super::super::ResearchPhase,
    owner_live: Option<bool>,
    /// The receipt digest a historical retirement stands on.
    binding: Option<String>,
    /// The head of the historical chain that was retired.
    head: Option<String>,
}

/// Retire the settled campaign at `campaign_dir`; returns the name it was kept under. Refuses, changing nothing, unless the lease
/// is an intact terminal chain with no live owner, nothing in the tree is a link or special file, and no archive of the same
/// intent exists. The caller must already hold the controller's own facts that no token, claim or restoration is outstanding.
pub fn retire_settled(campaign_dir: &Path, uid: u32) -> anyhow::Result<String> {
    retire_with(campaign_dir, uid, &|path| {
        let found = settled(path, uid)?;
        Ok(Proved {
            kind: txn::Kind::TerminalLease,
            intent_sha256: found.intent_sha256,
            events: found.events,
            final_phase: found.final_phase,
            owner_live: found.owner_live,
            binding: None,
            head: None,
        })
    })
}

/// Retire a campaign a schema-1 earlier boot left in flight, on the strength of its sealed settlement receipt: the receipt must
/// be the one bound to this exact original chain, and nothing may own the directory. The lease is never rewritten, so it still
/// reads `launching`; the receipt, kept beside the study's own records, says why that is no longer an obligation.
/// The receipt's own bytes and the identity of the study root it was sealed under: a copy of the same receipt under another study
/// root is not the same evidence.
/// The study root is bound as the campaign recorded it, not as it is numbered in this boot.
fn historical_binding(
    receipt: &super::historical::HistoricalSettlementV1,
    chain: &super::historical::LegacyChain,
) -> anyhow::Result<String> {
    let study = chain
        .intent
        .study_root
        .ok_or_else(|| anyhow::anyhow!("the historical campaign names no study root"))?;
    let mut bound = serde_json::to_vec(receipt)?;
    bound.extend_from_slice(format!("\n{}:{}", study.device, study.inode).as_bytes());
    Ok(stutter_core::hash::sha256_hex(&bound))
}

/// Once the study root is known: every historical retirement record that names a binding must still be the one the receipt beside
/// that study yields for the archive it kept. An error keeps admission blocked.
pub fn verify_historical_bindings(
    campaign_dir: &Path,
    study_dir: &Path,
    uid: u32,
) -> anyhow::Result<()> {
    let (parent, name) = parts(campaign_dir)?;
    let parent_dir = File::from(crate::syscall::open_dir_no_symlinks(parent)?);
    for record in txn::read_all(&parent_dir, parent, name, uid)? {
        if record.kind != txn::Kind::HistoricalReceipt {
            continue;
        }
        // `read_all` refuses a historical record without its binding, so none is skipped for lacking one.
        let bound = record
            .binding_sha256
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("HistoricalRetirementRecordIncomplete"))?;
        if record.state == txn::State::Abandoned {
            continue;
        }
        let archive = File::from(crate::syscall::open_dir_no_symlinks(
            &parent.join(&record.destination),
        )?);
        let (chain, receipt) = super::historical::verify_receipt(&archive, study_dir, uid)?;
        anyhow::ensure!(
            historical_binding(&receipt, &chain)? == *bound,
            "the historical retirement is not bound to the receipt beside this study"
        );
    }
    Ok(())
}

/// Whether any historical retirement record exists for this campaign location; a malformed or incomplete one is an error.
pub fn has_historical_records(campaign_dir: &Path, uid: u32) -> anyhow::Result<bool> {
    let (parent, name) = parts(campaign_dir)?;
    let parent_dir = File::from(crate::syscall::open_dir_no_symlinks(parent)?);
    Ok(txn::read_all(&parent_dir, parent, name, uid)?
        .iter()
        .any(|record| record.kind == txn::Kind::HistoricalReceipt))
}

/// A campaign left by an earlier boot records no filesystem, so only an unchanged device number, or the owner, tells
/// its study root from a copy of it.
fn require_certain_root(
    chain: &super::historical::LegacyChain,
    study_dir: &Path,
    uid: u32,
    confirmed_filesystem: Option<u64>,
) -> anyhow::Result<()> {
    let expected = chain
        .intent
        .study_root
        .ok_or_else(|| anyhow::anyhow!("the historical campaign names no study root"))?;
    let root = File::from(crate::syscall::open_dir_no_symlinks(study_dir)?);
    anyhow::ensure!(
        expected.is_certainly_root(&root, uid, confirmed_filesystem)?,
        "the study root cannot be told from a copy of it. After checking that {} is the genuine one, set \
         research_study_root_filesystem = \"{:x}\" and retire again",
        study_dir.display(),
        crate::syscall::filesystem_id(std::os::fd::AsFd::as_fd(&root))?
    );
    Ok(())
}

/// `confirmed_filesystem` is the owner's statement of which filesystem holds the genuine study root.
pub fn retire_historical(
    campaign_dir: &Path,
    study_dir: &Path,
    uid: u32,
    confirmed_filesystem: Option<u64>,
) -> anyhow::Result<String> {
    use std::os::unix::fs::MetadataExt as _;
    retire_with(campaign_dir, uid, &|path| {
        let lease = File::from(crate::syscall::open_dir_no_symlinks(path)?);
        let (chain, receipt) = super::historical::verify_receipt(&lease, study_dir, uid)?;
        require_certain_root(&chain, study_dir, uid, confirmed_filesystem)?;
        let meta = std::fs::symlink_metadata(path)?;
        anyhow::ensure!(meta.uid() == uid, "foreign campaign directory");
        let binding = historical_binding(&receipt, &chain)?;
        Ok(Proved {
            kind: txn::Kind::HistoricalReceipt,
            intent_sha256: receipt.intent_sha256,
            events: chain.events,
            final_phase: chain.final_phase,
            owner_live: super::flock_held(&meta),
            binding: Some(binding),
            head: Some(chain.chain_head_sha256.clone()),
        })
    })
}

fn retire_with(
    campaign_dir: &Path,
    uid: u32,
    prove: &dyn Fn(&Path) -> anyhow::Result<Proved>,
) -> anyhow::Result<String> {
    let (parent, name) = parts(campaign_dir)?;
    let before = prove(campaign_dir)?;
    anyhow::ensure!(
        before.owner_live == Some(false),
        "RetirementNeedsAnUnownedCampaign"
    );
    let parent_dir = File::from(crate::syscall::open_dir_no_symlinks(parent)?);
    let campaign = File::from(crate::syscall::openat_dir_nofollow(
        parent_dir.as_fd(),
        name,
    )?);
    anyhow::ensure!(
        crate::syscall::flock_exclusive_nonblocking(campaign.as_fd()),
        "RetirementNeedsAnUnownedCampaign"
    );
    // The same directory, now locked by us: the chain must still be what it was a moment ago.
    let locked = campaign.metadata()?;
    anyhow::ensure!(
        locked.is_dir() && locked.uid() == uid && locked.mode() & 0o077 == 0,
        "the campaign directory must be private and owned by this user"
    );
    let named = std::fs::symlink_metadata(campaign_dir)?;
    anyhow::ensure!(
        named.dev() == locked.dev() && named.ino() == locked.ino(),
        "the campaign path is no longer the directory that was locked"
    );
    let after = prove(campaign_dir)?;
    anyhow::ensure!(
        after.intent_sha256 == before.intent_sha256
            && after.events == before.events
            && after.final_phase == before.final_phase,
        "the campaign changed while it was being retired"
    );
    tree_is_plain(campaign_dir, uid, 0, &mut 0)?;
    let kept = retired_name(name, &before.intent_sha256);
    // The intention is durable before anything moves, so a crash anywhere below leaves a record that says exactly what was
    // happening to which directory.
    let mut record = txn::Txn::new(
        before.kind,
        (&before.intent_sha256, before.events),
        &locked,
        &kept,
    );
    record.binding_sha256 = before.binding.clone();
    record.archive_head_sha256 = before.head.clone();
    begin_or_retry(&parent_dir, parent, name, uid, &record)?;
    crate::syscall::rename_noreplace_at(parent_dir.as_fd(), name, &kept).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            anyhow::anyhow!("ArchiveAlreadyExists: {kept}")
        } else {
            anyhow::Error::from(error)
        }
    })?;
    sync_dir(&parent_dir)?;
    // Only now is the active location released.
    crate::syscall::mkdir_private_at(parent_dir.as_fd(), name)?;
    sync_dir(&parent_dir)?;
    let kept_path = parent.join(&kept);
    let reopened = prove(&kept_path).context("the retired campaign no longer verifies")?;
    anyhow::ensure!(
        reopened.intent_sha256 == before.intent_sha256
            && reopened.events == before.events
            && record.is_dir(
                &std::fs::symlink_metadata(&kept_path)?,
                &parent_dir.metadata()?
            ),
        "the retired campaign is not the one that was settled"
    );
    ensure_empty_release(campaign_dir, uid)?;
    record.mark(&parent_dir, name, txn::State::Completed)?;
    Ok(kept)
}

/// Record the intention, or take the one explicit retry transition: an earlier attempt of this very retirement that crashed before
/// anything moved (`Abandoned`) may be made `Prepared` again, but only for the same directory, destination and evidence. A record
/// still `Prepared` or `Completed`, or one for different evidence, is never reused: the caller must finish or refuse it first.
fn begin_or_retry(
    parent_dir: &File,
    parent: &Path,
    name: &str,
    uid: u32,
    record: &txn::Txn,
) -> anyhow::Result<()> {
    let earlier = txn::read_all(parent_dir, parent, name, uid)?
        .into_iter()
        .find(|old| old.intent_sha256 == record.intent_sha256);
    match earlier {
        None => record.prepare(parent_dir, name),
        Some(old) => {
            anyhow::ensure!(
                old.state == txn::State::Abandoned
                    && old.kind == record.kind
                    && old.events == record.events
                    && old.dir_inode == record.dir_inode
                    && old.destination == record.destination
                    && old.binding_sha256 == record.binding_sha256
                    && old.archive_head_sha256 == record.archive_head_sha256,
                "RetirementRecordNotRetryable"
            );
            record.clone().mark(parent_dir, name, txn::State::Prepared)
        }
    }
}

/// The active location is the empty, private directory of this user and nothing else.
fn ensure_empty_release(campaign_dir: &Path, uid: u32) -> anyhow::Result<()> {
    let released = File::from(crate::syscall::open_dir_no_symlinks(campaign_dir)?);
    let meta = released.metadata()?;
    anyhow::ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "the released campaign location is not private to this user"
    );
    anyhow::ensure!(
        std::fs::read_dir(campaign_dir)?.next().is_none(),
        "the released campaign location is not empty"
    );
    Ok(())
}

/// The archive is still the intact campaign the record names.
fn verify_archive(archive: &Path, uid: u32, record: &txn::Txn) -> anyhow::Result<()> {
    let (intent_sha256, events) = match record.kind {
        txn::Kind::TerminalLease => {
            let found = settled(archive, uid)?;
            (found.intent_sha256, found.events)
        }
        txn::Kind::HistoricalReceipt => {
            let dir = File::from(crate::syscall::open_dir_no_symlinks(archive)?);
            let chain = super::historical::verify_legacy_chain(&dir, uid)?;
            anyhow::ensure!(
                record.archive_head_sha256.as_deref() == Some(chain.chain_head_sha256.as_str()),
                "the retirement archive is not the chain generation that was recorded"
            );
            (chain.intent.digest()?, chain.events)
        }
    };
    anyhow::ensure!(
        intent_sha256 == record.intent_sha256 && events == record.events,
        "the retirement archive is not the campaign that was recorded"
    );
    Ok(())
}

/// Finish a retirement a crash interrupted, but only one this module recorded and only against the exact directory it recorded.
/// A sibling that merely has the right name proves nothing, and neither does an empty active location a reboot's tmpfiles
/// recreated. An error means a record exists that matches neither "nothing moved" nor "moved and archived intact": the caller
/// must keep admission blocked. Returns whether a retirement was completed.
pub fn finish_interrupted(campaign_dir: &Path, uid: u32) -> anyhow::Result<bool> {
    let (parent, name) = parts(campaign_dir)?;
    let parent_dir = File::from(crate::syscall::open_dir_no_symlinks(parent)?);
    let mut finished = false;
    for mut record in txn::read_all(&parent_dir, parent, name, uid)? {
        if record.state != txn::State::Prepared {
            continue;
        }
        let active = std::fs::symlink_metadata(campaign_dir);
        let beside = parent_dir.metadata()?;
        match std::fs::symlink_metadata(parent.join(&record.destination)) {
            Ok(meta) if record.is_dir(&meta, &beside) => {
                verify_archive(&parent.join(&record.destination), uid, &record)?;
                match active {
                    Ok(meta) if meta.is_dir() => ensure_empty_release(campaign_dir, uid)?,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        crate::syscall::mkdir_private_at(parent_dir.as_fd(), name)?;
                        sync_dir(&parent_dir)?;
                        ensure_empty_release(campaign_dir, uid)?;
                    }
                    _ => anyhow::bail!(
                        "the active campaign location is neither released nor missing"
                    ),
                }
                record.mark(&parent_dir, name, txn::State::Completed)?;
                finished = true;
            }
            // Nothing moved: the recorded campaign must still stand exactly where it was.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => match active {
                Ok(meta) if record.is_dir(&meta, &beside) => {
                    record.mark(&parent_dir, name, txn::State::Abandoned)?;
                }
                _ => anyhow::bail!(
                    "a retirement record has neither its campaign in place nor its archive"
                ),
            },
            _ => anyhow::bail!("the retirement archive is not the directory that was recorded"),
        }
    }
    Ok(finished)
}

#[cfg(test)]
#[path = "campaign_retire_tests.rs"]
mod tests;
