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
/// again: re-admission needs a distinct, separately authorized intent.
pub fn is_retired(campaign_dir: &Path, digest: &str) -> bool {
    let Ok((parent, name)) = parts(campaign_dir) else {
        return false;
    };
    std::fs::symlink_metadata(parent.join(retired_name(name, digest))).is_ok()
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
    intent_sha256: String,
    events: u32,
    final_phase: super::super::ResearchPhase,
    owner_live: Option<bool>,
}

/// Retire the settled campaign at `campaign_dir`; returns the name it was kept under. Refuses, changing nothing, unless the lease
/// is an intact terminal chain with no live owner, nothing in the tree is a link or special file, and no archive of the same
/// intent exists. The caller must already hold the controller's own facts that no token, claim or restoration is outstanding.
pub fn retire_settled(campaign_dir: &Path, uid: u32) -> anyhow::Result<String> {
    retire_with(campaign_dir, uid, &|path| {
        let found = settled(path, uid)?;
        Ok(Proved {
            intent_sha256: found.intent_sha256,
            events: found.events,
            final_phase: found.final_phase,
            owner_live: found.owner_live,
        })
    })
}

/// Retire a campaign a schema-1 earlier boot left in flight, on the strength of its sealed settlement receipt: the receipt must
/// be the one bound to this exact original chain, and nothing may own the directory. The lease is never rewritten, so it still
/// reads `launching`; the receipt, kept beside the study's own records, says why that is no longer an obligation.
pub fn retire_historical(
    campaign_dir: &Path,
    study_dir: &Path,
    uid: u32,
) -> anyhow::Result<String> {
    use std::os::unix::fs::MetadataExt as _;
    retire_with(campaign_dir, uid, &|path| {
        let lease = File::from(crate::syscall::open_dir_no_symlinks(path)?);
        let (chain, receipt) = super::historical::verify_receipt(&lease, study_dir, uid)?;
        let meta = std::fs::symlink_metadata(path)?;
        anyhow::ensure!(meta.uid() == uid, "foreign campaign directory");
        Ok(Proved {
            intent_sha256: receipt.intent_sha256,
            events: chain.events,
            final_phase: chain.final_phase,
            owner_live: super::flock_held(&meta),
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
        reopened.intent_sha256 == before.intent_sha256 && reopened.events == before.events,
        "the retired campaign is not the one that was settled"
    );
    Ok(kept)
}

/// Finish a retirement a crash interrupted between keeping the directory and recreating the empty one. It only ever creates the
/// missing private directory, and only when a retired sibling proves that is what happened.
pub fn finish_interrupted(campaign_dir: &Path) -> anyhow::Result<bool> {
    let (parent, name) = parts(campaign_dir)?;
    if std::fs::symlink_metadata(campaign_dir).is_ok() {
        return Ok(false);
    }
    let prefix = format!("{name}{RETIRED}");
    let interrupted = std::fs::read_dir(parent)?.any(|entry| {
        entry.is_ok_and(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
    });
    if !interrupted {
        return Ok(false);
    }
    let parent_dir = File::from(crate::syscall::open_dir_no_symlinks(parent)?);
    crate::syscall::mkdir_private_at(parent_dir.as_fd(), name)?;
    sync_dir(&parent_dir)?;
    Ok(true)
}

#[cfg(test)]
#[path = "campaign_retire_tests.rs"]
mod tests;
