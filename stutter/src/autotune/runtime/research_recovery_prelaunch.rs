//! Exact pre-dispatch and no-attempt recovery proofs.
use std::{
    fs::File,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::MetadataExt,
    },
    path::Path,
};

use super::{
    CampaignLease, RecoveredChild, ResearchIntentV1, ResearchJournal, ResearchPhase, build_schedule,
};

/// A durable started marker with no attempt directory means the driver crashed before dispatch
/// arming could publish a context or expose a launch request. Prior sealed slots must still have
/// their exact dispatch directories; unknown entries keep recovery fail-closed.
pub(super) fn has_started_attempt_without_dispatch(
    lease: &CampaignLease,
    study_path: Option<&Path>,
) -> anyhow::Result<bool> {
    let Some((campaign, intent)) = open_campaign(lease, study_path)? else {
        return Ok(false);
    };
    let journal_dir = crate::syscall::openat_dir_nofollow(campaign.as_fd(), "journal")?;
    let (journal, adopted) = ResearchJournal::open_for_recovery(
        journal_dir,
        crate::syscall::geteuid(),
        build_schedule(&intent)?,
    )?;
    let Some(adopted) = adopted else {
        return Ok(false);
    };
    let settled_slots = journal.sealed_tries_of_recovery()?;
    let dispatch = File::from(crate::syscall::openat_dir_nofollow(
        campaign.as_fd(),
        "dispatch",
    )?);
    let mut actual = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dispatch.as_raw_fd()))? {
        actual.insert(
            entry?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid dispatch entry"))?,
        );
    }
    let expected: std::collections::BTreeSet<_> =
        settled_slots.iter().map(|slot| slot.dir_name()).collect();
    if actual != expected {
        return Ok(false);
    }
    match crate::syscall::openat_dir_nofollow(dispatch.as_fd(), &adopted.dir_name()) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Ok(_) | Err(_) => Ok(false),
    }
}

/// Open the study's campaign directory and its frozen intent, re-verifying ownership, identity
/// and that the intent still matches the lease.
pub(super) fn open_campaign(
    lease: &CampaignLease,
    study_path: Option<&Path>,
) -> anyhow::Result<Option<(File, ResearchIntentV1)>> {
    let Some(expected) = lease.study_root() else {
        anyhow::ensure!(study_path.is_none(), "UnsafeToResume: study root changed");
        return Ok(None);
    };
    let path =
        study_path.ok_or_else(|| anyhow::anyhow!("UnsafeToResume: study root unavailable"))?;
    let uid = crate::syscall::geteuid();
    let root = File::from(crate::syscall::open_dir_no_symlinks(path)?);
    let metadata = root.metadata()?;
    anyhow::ensure!(
        metadata.is_dir()
            && metadata.uid() == uid
            && metadata.mode() & 0o077 == 0
            && metadata.dev() == expected.device
            && metadata.ino() == expected.inode,
        "UnsafeToResume: study root identity changed"
    );
    let campaign = File::from(crate::syscall::openat_dir_nofollow(
        root.as_fd(),
        lease
            .intent_sha256()
            .get(..16)
            .ok_or_else(|| anyhow::anyhow!("invalid digest"))?,
    )?);
    let metadata = campaign.metadata()?;
    anyhow::ensure!(
        metadata.uid() == uid && metadata.mode() & 0o077 == 0,
        "untrusted study campaign"
    );
    let bytes =
        crate::autotune::research::report_store::read_private(&campaign, "intent.json", uid)?;
    let intent: ResearchIntentV1 = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(
        intent.uid == uid
            && intent.study_root == Some(expected)
            && intent.digest()? == lease.intent_sha256(),
        "UnsafeToResume: study intent mismatch"
    );
    Ok(Some((campaign, intent)))
}

/// A lease can still say AwaitSafeWindow after the driver has journalled and launched an attempt.
/// The separate study journal must therefore independently prove that no attempt was started.
pub(super) fn verify_no_attempts(
    lease: &CampaignLease,
    study_path: Option<&Path>,
) -> anyhow::Result<()> {
    let Some((campaign, intent)) = open_campaign(lease, study_path)? else {
        return Ok(());
    };
    for name in ["journal", "dispatch", "evidence"] {
        let dir = File::from(crate::syscall::openat_dir_nofollow(campaign.as_fd(), name)?);
        let metadata = dir.metadata()?;
        anyhow::ensure!(
            metadata.uid() == crate::syscall::geteuid() && metadata.mode() & 0o077 == 0,
            "untrusted study directory"
        );
        anyhow::ensure!(
            std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))?
                .next()
                .is_none(),
            "UnsafeToResume: attempt records require settlement verification"
        );
    }
    // A child study's attempts live under `studies/<study>/`, never in the flat directories above.
    // A child that only began (its directories exist) and never started an attempt is fine; one whose
    // journal or dispatch holds anything needs settlement verification.
    let studies = match crate::syscall::openat_dir_nofollow(campaign.as_fd(), "studies") {
        Ok(dir) => Some(File::from(dir)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let mut recovered = Vec::new();
    if let Some(studies) = studies {
        let plan = crate::autotune::research::child_study::plan(&intent)?;
        for entry in std::fs::read_dir(format!("/proc/self/fd/{}", studies.as_raw_fd()))? {
            let name = entry?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid child study name"))?;
            let study = File::from(crate::syscall::openat_dir_nofollow(studies.as_fd(), &name)?);
            let metadata = study.metadata()?;
            anyhow::ensure!(
                metadata.uid() == crate::syscall::geteuid() && metadata.mode() & 0o077 == 0,
                "untrusted child study directory"
            );
            for part in ["journal", "dispatch", "evidence"] {
                let dir = File::from(crate::syscall::openat_dir_nofollow(study.as_fd(), part)?);
                anyhow::ensure!(
                    std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))?
                        .next()
                        .is_none(),
                    "UnsafeToResume: child study records require settlement verification"
                );
            }
            let uid = crate::syscall::geteuid();
            let child: ResearchIntentV1 = serde_json::from_slice(
                &crate::autotune::research::report_store::read_private(&study, "intent.json", uid)?,
            )?;
            anyhow::ensure!(
                crate::autotune::research::child_verify::derived_from(&child, &intent, &name),
                "UnsafeToResume: a child study intent differs"
            );
            let planned = plan
                .iter()
                .find(|item| item.study_sha256.get(..16) == Some(name.as_str()))
                .ok_or_else(|| anyhow::anyhow!("UnsafeToResume: child study is not planned"))?
                .clone();
            let journal = ResearchJournal::open(
                crate::syscall::openat_dir_nofollow(study.as_fd(), "journal")?,
                uid,
                build_schedule(&child)?,
            )?;
            let evidence = File::from(crate::syscall::openat_dir_nofollow(
                study.as_fd(),
                "evidence",
            )?);
            let report = crate::autotune::research::report_store::build_from_dirs(
                &child, &journal, &evidence,
            )?;
            recovered.push(RecoveredChild {
                dir: study,
                study: planned,
                report,
            });
        }
        recovered.sort_by_key(|item| {
            plan.iter()
                .position(|study| study.study_sha256 == item.study.study_sha256)
                .unwrap_or(usize::MAX)
        });
    }
    super::slots::verify_no_slot_attempts(&campaign, crate::syscall::geteuid(), &intent)?;
    // Even without a launch, a funnel may have applied a profile while awaiting a safe window.
    super::restore_profiles(study_path, &intent)?;
    let allow_new = !matches!(
        lease.phase(),
        ResearchPhase::Completed | ResearchPhase::Blocked | ResearchPhase::Aborted
    );
    super::record_recovered_children(
        &campaign,
        crate::syscall::geteuid(),
        &intent,
        recovered,
        allow_new,
    )?;
    if lease.phase() == ResearchPhase::Restoring {
        anyhow::ensure!(
            super::has_prepared_finalization(
                &campaign,
                crate::syscall::geteuid(),
                lease.intent_sha256(),
            )?,
            "UnsafeToResume: restoring lease has no prepared finalization"
        );
    }
    Ok(())
}
