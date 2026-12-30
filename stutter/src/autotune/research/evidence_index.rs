//! The campaign's own immutable copy of the receipts its terminal verdict was judged from. Operator receipts (the fault
//! matrix with its raw records, the deploy receipt) live in the study root, where a newer file replaces an older one.
//! Finalization copies the ones it judges into the campaign directory and lists their digests, once. From then on the
//! verdict is read from those copies, as of the moment and boot they were taken, or not at all.

use std::{
    collections::BTreeSet,
    fs::File,
    io::Read,
    os::fd::AsFd,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::autotune::research::{
    deploy_qualification::DeployReview,
    deploy_receipt::DeployReceipt,
    fault_matrix::{self, FaultMatrixReceipt},
    newest_record::{Newest, newest_with_bytes},
    report_store::{read_private, write_new_bounded},
};

const INDEX_FILE: &str = "evidence-index.json";
const INDEXED_DIR: &str = "indexed";
const FAULT_NAME: &str = "fault-matrix-indexed.json";
const DEPLOY_NAME: &str = "deploy-receipt-indexed.json";
const REVIEW_NAME: &str = "deploy-review-indexed.json";
/// Wide enough for the validation log the owner's review names.
const MAX_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    /// Relative to the indexed directory.
    name: String,
    sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    schema: u32,
    captured_unix: u64,
    boot_id: Option<String>,
    files: Vec<Entry>,
}

/// Where receipts are to be read from, and as of when.
#[derive(Debug, PartialEq, Eq)]
pub struct Judged {
    pub root: PathBuf,
    pub now_unix: u64,
    pub boot_id: Option<String>,
}

/// What is at `name` in `dir`: `Ok(None)` only when nothing is there; a file that cannot be opened without following a link,
/// is not a regular file, is larger than the bound or cannot be read is a refusal, never an absence (P-03).
fn read_in(dir: &File, name: &str) -> anyhow::Result<Option<Vec<u8>>> {
    let file = match crate::syscall::openat_nofollow(dir.as_fd(), name) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(anyhow::anyhow!("{name} cannot be opened safely: {error}")),
    };
    anyhow::ensure!(file.metadata()?.is_file(), "{name} is not a regular file");
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "{name} is larger than the bound"
    );
    Ok(Some(bytes))
}

fn child_dir(parent: &File, name: &str) -> anyhow::Result<File> {
    match crate::syscall::mkdir_private_at(parent.as_fd(), name) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(error.into());
        }
        _ => {}
    }
    Ok(File::from(crate::syscall::openat_dir_nofollow(
        parent.as_fd(),
        name,
    )?))
}

/// Copy `bytes` to `name` in `dir` and list it as `listed`. A copy left by an interrupted attempt must be the same.
fn keep(
    dir: &File,
    uid: u32,
    name: &str,
    listed: String,
    bytes: &[u8],
    files: &mut Vec<Entry>,
) -> anyhow::Result<()> {
    if let Err(error) = write_new_bounded(dir, name, bytes, MAX_BYTES) {
        anyhow::ensure!(
            read_private(dir, name, uid).is_ok_and(|kept| kept == bytes),
            "indexed evidence {listed} not kept: {error:#}"
        );
    }
    files.push(Entry {
        name: listed,
        sha256: stutter_core::hash::sha256_hex(bytes),
    });
    Ok(())
}

/// Take the index, once. A receipt that is absent or unreadable now stays absent for this campaign.
pub fn record(
    root: &Path,
    campaign: &File,
    uid: u32,
    now_unix: u64,
    boot_id: Option<String>,
) -> anyhow::Result<()> {
    if read_private(campaign, INDEX_FILE, uid).is_ok() {
        return Ok(());
    }
    let indexed = child_dir(campaign, INDEXED_DIR)?;
    let mut files = Vec::new();
    // Only this campaign's own matrix is kept, named for the intent its directory holds.
    let binding = read_private(campaign, "intent.json", uid)
        .ok()
        .and_then(|bytes| {
            serde_json::from_slice::<crate::autotune::research::ResearchIntentV1>(&bytes).ok()
        })
        .and_then(|intent| fault_matrix::CampaignBinding::of(&intent).ok());
    if let Some(binding) = binding
        && let Newest::Found((receipt, bytes)) =
            newest_with_bytes::<FaultMatrixReceipt>(root, &binding.file_prefix(), |receipt| {
                receipt.captured_unix
            })
    {
        keep(
            &indexed,
            uid,
            FAULT_NAME,
            FAULT_NAME.into(),
            &bytes,
            &mut files,
        )?;
        let source = crate::syscall::open_dir_no_symlinks(&root.join(fault_matrix::EVIDENCE_DIR))
            .map(File::from)
            .ok();
        if let Some(source) = source {
            let target = child_dir(&indexed, fault_matrix::EVIDENCE_DIR)?;
            let digests: BTreeSet<&str> = receipt
                .cases
                .iter()
                .map(|case| case.evidence_sha256.as_str())
                .filter(|digest| {
                    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
                })
                .collect();
            for digest in digests {
                let name = format!("{digest}.json");
                if let Some(bytes) = read_in(&source, &name)? {
                    let listed = format!("{}/{name}", fault_matrix::EVIDENCE_DIR);
                    keep(&target, uid, &name, listed, &bytes, &mut files)?;
                }
            }
        }
    }
    if let Newest::Found((_, bytes)) =
        newest_with_bytes::<DeployReceipt>(root, "deploy-receipt-", |receipt| receipt.captured_unix)
    {
        keep(
            &indexed,
            uid,
            DEPLOY_NAME,
            DEPLOY_NAME.into(),
            &bytes,
            &mut files,
        )?;
    }
    // G8 reads the owner's review and the validation log it names from the same place as the receipt.
    if let Newest::Found((review, bytes)) =
        newest_with_bytes::<DeployReview>(root, "deploy-review-", |review| review.reviewed_unix)
    {
        keep(
            &indexed,
            uid,
            REVIEW_NAME,
            REVIEW_NAME.into(),
            &bytes,
            &mut files,
        )?;
        let digest = review.nix_validation_receipt_sha256;
        if digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            let name = format!("nix-validation-{digest}.log");
            let source = crate::syscall::open_dir_no_symlinks(root).map(File::from)?;
            if let Some(bytes) = read_in(&source, &name)? {
                keep(&indexed, uid, &name, name.clone(), &bytes, &mut files)?;
            }
        }
    }
    let index = Index {
        schema: 1,
        captured_unix: now_unix,
        boot_id,
        files,
    };
    write_new_bounded(
        campaign,
        INDEX_FILE,
        &serde_json::to_vec_pretty(&index)?,
        MAX_BYTES,
    )
}

/// The names present in `dir` and, one level down, in its fault records.
fn present(dir: &Path) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name().into_string().ok()?;
        if name == fault_matrix::EVIDENCE_DIR {
            for record in std::fs::read_dir(entry.path()).ok()? {
                let record = record.ok()?.file_name().into_string().ok()?;
                names.insert(format!("{name}/{record}"));
            }
        } else {
            names.insert(name);
        }
    }
    Some(names)
}

/// Before finalization, the study root as of `now_unix` in this boot; after it, the campaign's own copies as of the
/// index. `Err` when an index exists and the copies are not exactly the ones it lists.
pub fn judged(
    root: &Path,
    intent_sha256: &str,
    uid: u32,
    now_unix: u64,
    boot_id: Option<String>,
) -> Result<Judged, &'static str> {
    const WHY: &str = "EvidenceIndexMismatch";
    let live = || {
        Ok(Judged {
            root: root.to_path_buf(),
            now_unix,
            boot_id: boot_id.clone(),
        })
    };
    let campaign_path = root.join(intent_sha256.get(..16).ok_or(WHY)?);
    let campaign = match crate::syscall::open_dir_no_symlinks(&campaign_path) {
        Ok(dir) => File::from(dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return live(),
        Err(_) => return Err(WHY),
    };
    if crate::syscall::openat_nofollow(campaign.as_fd(), INDEX_FILE)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return live();
    }
    let index: Index = read_private(&campaign, INDEX_FILE, uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(|index: &Index| index.schema == 1)
        .ok_or(WHY)?;
    let directory = campaign_path.join(INDEXED_DIR);
    let mut listed = BTreeSet::new();
    for entry in &index.files {
        let unchanged =
            crate::syscall::open_dir_no_symlinks(directory.join(&entry.name).parent().ok_or(WHY)?)
                .ok()
                .and_then(|dir| {
                    read_in(
                        &File::from(dir),
                        directory.join(&entry.name).file_name()?.to_str()?,
                    )
                    .ok()
                    .flatten()
                })
                .is_some_and(|bytes| stutter_core::hash::sha256_hex(&bytes) == entry.sha256);
        if !unchanged || !listed.insert(entry.name.clone()) {
            return Err(WHY);
        }
    }
    if present(&directory).ok_or(WHY)? != listed {
        return Err(WHY);
    }
    Ok(Judged {
        root: directory,
        now_unix: index.captured_unix,
        boot_id: index.boot_id,
    })
}

#[cfg(test)]
#[path = "evidence_index_tests.rs"]
mod tests;
