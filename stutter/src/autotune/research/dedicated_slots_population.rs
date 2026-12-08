//! The population of a campaign's reserved dedicated slots, reconciled from its own records (Audit 34 section 3D; Audit 35
//! sections 6.2 and 6.3).
use std::{fs::File, os::fd::AsFd};

use super::*;

/// What the campaign's own records say of one reserved dedicated slot (Audit 34 section 3D), reconciled both ways between the
/// frozen plan, the durable started record, the terminal record and the launch tree, so a restart never mistakes a slot that
/// started for one that did not.
pub(crate) enum SlotState {
    /// No started record, terminal record or launch tree: nothing was started.
    NotStarted,
    /// It has its terminal record; its complete launch tree, if any, is what replay and retirement re-prove.
    Recorded {
        launch: Option<(File, crate::autotune::research::ResearchIntentV1)>,
    },
    /// Started and interrupted before its launch tree held anything that could launch (no tree, or a partial one of empty
    /// directories): provably nothing launched. The bytes are what the partial tree holds.
    Prelaunch { tree_bytes: u64 },
    /// Started and interrupted with its complete launch tree: settled through its own journal and driver.
    Interrupted {
        launch: File,
        intent: crate::autotune::research::ResearchIntentV1,
    },
}

/// The launch tree of `case`: complete (its stored intent the derived one), partial (empty directories only, no intent yet) or
/// absent. Anything else, or a foreign intent, is an error.
enum Tree {
    Absent,
    Partial(u64),
    Complete(Box<(File, crate::autotune::research::ResearchIntentV1)>),
}

fn tree_of(
    campaign: &File,
    uid: u32,
    parent: &crate::autotune::research::ResearchIntentV1,
    slot: &ObligationV1,
) -> anyhow::Result<Tree> {
    use std::os::unix::fs::MetadataExt;
    let Some(launch) = proof::open_launch(campaign, &slot.case_id)? else {
        return Ok(Tree::Absent);
    };
    let meta = launch.metadata()?;
    anyhow::ensure!(
        meta.uid() == uid && meta.mode() & 0o077 == 0,
        "untrusted dedicated slot directory"
    );
    let names = proof::names_of(&launch)?;
    if names.iter().any(|name| name == "intent.json") {
        let intent = proof::slot_intent(parent, &slot.case_id, budget_of(slot))?;
        anyhow::ensure!(
            read_private(&launch, "intent.json", uid)? == serde_json::to_vec(&intent)?,
            "UnsafeToResume: a dedicated slot intent is not derived from the campaign's"
        );
        return Ok(Tree::Complete(Box::new((launch, intent))));
    }
    // The launch tree is created, then its three directories, then its intent: before the intent nothing could be armed.
    for name in &names {
        anyhow::ensure!(
            ["journal", "dispatch", "evidence"].contains(&name.as_str()),
            "UnsafeToResume: a partial dedicated slot tree holds {name}"
        );
        let sub = File::from(crate::syscall::openat_dir_nofollow(launch.as_fd(), name)?);
        anyhow::ensure!(
            proof::names_of(&sub)?.is_empty(),
            "UnsafeToResume: a partial dedicated slot tree is not empty"
        );
    }
    Ok(Tree::Partial(
        crate::autotune::research::campaign_budget::tree_bytes(&launch)?,
    ))
}

/// Every reserved dedicated slot of the campaign's frozen plan, in plan order, with what its records say. A launch tree for no
/// reserved slot, a tree or terminal outcome without the started record it needs, a blocked slot with a tree, or a started
/// record that is not this campaign's is an error: ambiguity keeps the campaign fenced and is never rerun.
pub(crate) fn population(
    campaign: &File,
    uid: u32,
    parent: &crate::autotune::research::ResearchIntentV1,
) -> anyhow::Result<Vec<(String, SlotState)>> {
    let plan = ObligationPlanV1::for_intent(parent)?;
    let (intent_sha256, plan_digest) = (parent.digest()?, plan_sha256(&plan)?);
    let reserved: Vec<&ObligationV1> = plan
        .obligations
        .iter()
        .filter(|slot| slot.disposition == ObligationDisposition::DedicatedLongSlot)
        .collect();
    if let Ok(dir) = crate::syscall::openat_dir_nofollow(campaign.as_fd(), DIR) {
        for name in proof::names_of(&File::from(dir))? {
            if let Some(case) = name.strip_suffix(".launch") {
                anyhow::ensure!(
                    reserved.iter().any(|slot| slot.case_id == case),
                    "UnsafeToResume: a launch tree for no reserved dedicated slot"
                );
            }
        }
    }
    let mut found = Vec::new();
    for slot in reserved {
        let case = slot.case_id.as_str();
        let started = read_started(campaign, uid, case)?;
        if let Some(started) = &started {
            anyhow::ensure!(
                started_is_own(started, case, &intent_sha256, &plan_digest, &parent.boot_id),
                "DedicatedSlotStartedRecordForeign:{case}"
            );
        }
        let tree = tree_of(campaign, uid, parent, slot)?;
        let state = match (read_record(campaign, uid, case)?, started, tree) {
            (Some(record), None, Tree::Absent) if record.outcome == "blocked" => {
                SlotState::Recorded { launch: None }
            }
            // The same relationship replay enforces (Audit 35 section 6.2): an execution has its complete tree, only a slot
            // sealed as interrupted before its launch may keep a partial one, and a failure without a tree failed before it.
            (Some(record), Some(_), Tree::Complete(complete)) if record.outcome != "blocked" => {
                SlotState::Recorded {
                    launch: Some(*complete),
                }
            }
            (Some(record), Some(_), Tree::Partial(_))
                if record.outcome == "failed" && record.code == PRELAUNCH_CODE =>
            {
                SlotState::Recorded { launch: None }
            }
            // Only a failure that charged no evidence bytes failed before its tree held an intent (Audit 36 section 9.4).
            (Some(record), Some(_), Tree::Absent)
                if record.outcome == "failed" && record.spent.evidence_bytes == 0 =>
            {
                SlotState::Recorded { launch: None }
            }
            (None, None, Tree::Absent) => SlotState::NotStarted,
            (None, Some(_), Tree::Absent) => SlotState::Prelaunch { tree_bytes: 0 },
            (None, Some(_), Tree::Partial(tree_bytes)) => SlotState::Prelaunch { tree_bytes },
            (None, Some(_), Tree::Complete(complete)) => {
                let (launch, intent) = *complete;
                SlotState::Interrupted { launch, intent }
            }
            _ => anyhow::bail!(
                "UnsafeToResume: dedicated slot {case} has contradictory started, terminal and launch records"
            ),
        };
        found.push((case.to_owned(), state));
    }
    Ok(found)
}
