//! Every started try of a historical campaign (Audit 32 section 2). The journal, reopened for recovery, names the population:
//! the one adopted unsealed try and every sealed one. The dispatch root is reconciled against it in both directions: a
//! directory the journal does not name is stray, and a started try with no directory has nothing that proves it never
//! launched. Each earlier try is then proved on its own records (its context, every ticket and claim, its launch record, as the
//! original boot wrote them) and on the witnesses of now (its unit can start nothing, nothing of its study domain runs); a
//! sealed outcome alone settles nothing.
use std::{
    fs::File,
    os::fd::{AsFd, AsRawFd},
};

use serde::{Deserialize, Serialize};

use super::{attempt_population, contradiction, refused};
use crate::autotune::research::{
    ResearchIntentV1, ResearchJournal,
    dispatch_context::{launch_marker_present, read_context},
    journal::AttemptSlot,
    launch_record::{read_launch_record_of_boot, request_settled},
    launch_ticket::{ClaimEvidence, verify_claims_readonly},
    launch_txn::UnitState,
    recovery_gather::RecoveryWitnesses,
    user_launcher::launch_unit_name,
};

/// One earlier try as the settlement judged it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TryEvidence {
    pub dir: String,
    pub unit_name: String,
    pub invocation_id: Option<String>,
    pub launch_sent: bool,
    pub claims: Vec<ClaimEvidence>,
    pub population: Vec<(String, String)>,
}

/// One started try as the journal names it, with its own dispatch records.
pub(crate) struct StartedTry {
    pub(crate) name: String,
    pub(crate) slot: AttemptSlot,
    pub(crate) sealed: bool,
    pub(crate) dir: File,
    pub(crate) context: crate::autotune::research::dispatch_context::DispatchContextV1,
    pub(crate) claims: Vec<ClaimEvidence>,
}

/// The started tries of one study, reconciled in both directions against its dispatch root (`None` when it has none): every
/// sealed try and the one the journal adopted as unsealed must have their own directory, whose context is that try's and whose
/// every ticket and claim verify, and no directory may be one the journal does not name. Historical settlement and retirement
/// both judge a study on exactly this population.
pub(crate) fn started_population(
    journal: &ResearchJournal,
    adopted: Option<&AttemptSlot>,
    dispatch: Option<&File>,
    intent: &ResearchIntentV1,
    uid: u32,
) -> anyhow::Result<Vec<StartedTry>> {
    let mut started: std::collections::BTreeMap<String, (AttemptSlot, bool)> = journal
        .sealed_tries_of_recovery()
        .map_err(refused)?
        .into_iter()
        .map(|slot| (slot.dir_name(), (slot, true)))
        .collect();
    if let Some(slot) = adopted {
        started.insert(slot.dir_name(), (slot.clone(), false));
    }
    let mut present = std::collections::BTreeSet::new();
    if let Some(dispatch) = dispatch {
        for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dispatch.as_raw_fd()))? {
            let name = entry?
                .file_name()
                .into_string()
                .map_err(|_| contradiction("a dispatch entry has an unreadable name"))?;
            if present.len() >= super::MAX_ENTRIES {
                return Err(contradiction("too many tries to reconcile"));
            }
            if !started.contains_key(&name) {
                return Err(contradiction(format!(
                    "UnsafeToResume: try {name} is neither the adopted one nor sealed"
                )));
            }
            present.insert(name);
        }
    }
    // The other direction: every started try needs its own records. Nothing else proves a started try never launched.
    if let Some(name) = started.keys().find(|name| !present.contains(*name)) {
        return Err(contradiction(format!(
            "UnsafeToResume: started try {name} has no dispatch records; nothing proves it never launched"
        )));
    }
    let digest = intent.digest()?;
    let mut out = Vec::new();
    for (name, (slot, sealed)) in started {
        let Some(dispatch) = dispatch else { break };
        let dir = File::from(crate::syscall::openat_dir_nofollow(
            dispatch.as_fd(),
            &name,
        )?);
        let context = read_context(&dir, uid).map_err(refused)?;
        if context.slot != slot || context.intent.digest()? != digest {
            return Err(contradiction(format!(
                "UnsafeToResume: try {name} has a dispatch context that is not its own"
            )));
        }
        let claims = verify_claims_readonly(&dir, uid, &context).map_err(refused)?;
        out.push(StartedTry {
            name,
            slot,
            sealed,
            dir,
            context,
            claims,
        });
    }
    Ok(out)
}

/// Reconcile the dispatch root with the journal's started tries and prove every try other than `adopted`. Returns the earlier
/// tries, sorted by directory name.
pub(super) fn reconcile(
    journal: &ResearchJournal,
    dispatch: &File,
    adopted: &AttemptSlot,
    intent: &ResearchIntentV1,
    uid: u32,
    witnesses: &mut RecoveryWitnesses,
) -> anyhow::Result<Vec<TryEvidence>> {
    let digest = intent.digest()?;
    let mut out = Vec::new();
    let population = started_population(journal, Some(adopted), Some(dispatch), intent, uid)?;
    for StartedTry {
        name,
        slot,
        dir,
        context,
        claims,
        ..
    } in population.into_iter().filter(|started| started.sealed)
    {
        let record = read_launch_record_of_boot(&dir, uid, &intent.boot_id).map_err(refused)?;
        let unit = launch_unit_name(&digest, slot.index, slot.attempt)?;
        if record
            .unit_name
            .as_deref()
            .is_some_and(|named| named != unit)
        {
            return Err(contradiction(format!(
                "UnsafeToResume: sealed try {name}'s launch record names a different unit"
            )));
        }
        let marker = launch_marker_present(&dir, uid).map_err(refused)?;
        let current = (witnesses.unit_state)(&unit).ok();
        let settled = if record.sent {
            let invocation = match current {
                Some(UnitState::Finished) => (witnesses.unit_invocation)(&unit).ok().flatten(),
                _ => None,
            };
            request_settled(&record, current, invocation.as_deref())
        } else {
            // A request marked but never recorded sent may still have reached the user manager: only its unit's absence now
            // settles it.
            !marker || current == Some(UnitState::Absent)
        };
        anyhow::ensure!(
            settled,
            "UnsafeToResume: earlier try {name}'s launch request is not settled"
        );
        anyhow::ensure!(
            (witnesses.process_tree_settled)(&dir, &context).ok() == Some(true),
            "UnsafeToResume: earlier try {name}'s study domain is not shown clear"
        );
        out.push(TryEvidence {
            dir: name.clone(),
            unit_name: unit,
            invocation_id: record.invocation_id,
            launch_sent: record.sent,
            claims,
            population: attempt_population(&dir, uid)?,
        });
    }
    Ok(out)
}
