//! PLAN.md 7.1: the frozen records a study writes beside its `intent.json`. Each is derived from that intent and its
//! schedule; `manifest.json` holds their digests, so a record changed afterwards is found.

use std::{collections::BTreeMap, fs::File};

use serde_json::{Value, json};

use super::{
    ResearchIntentV1,
    child_study::ChildStudy,
    driver::build_schedule,
    features,
    report_store::{read_private, write_new},
};

const MANIFEST: &str = "manifest.json";
const RECORDS: [&str; 5] = [
    "intent.json",
    "design.json",
    "source-and-host.json",
    "scheduler-plan.json",
    "eligibility-matrix.json",
];

fn design(intent: &ResearchIntentV1, study: &ChildStudy) -> anyhow::Result<Value> {
    Ok(json!({
        "study_sha256": study.study_sha256,
        "profile": study.profile,
        "stage": study.stage,
        // What the schedule is seeded from (`build_schedule`): the child intent, not the study's own digest.
        "seed": intent.digest()?.get(..16),
        "min_attempts": study.min_attempts,
        "max_attempts": intent.max_attempts,
        "treatment": intent.treatment,
        "confirmation_rule": intent.confirmation_rule,
        "initialization": intent.initialization,
    }))
}

fn source_and_host(intent: &ResearchIntentV1) -> Value {
    json!({
        "app_id": intent.app_id,
        "build_id": intent.build_id,
        "uid": intent.uid,
        "boot_id": intent.boot_id,
        "session_id": intent.session_id,
        "steam_client": intent.steam_client,
        "source_sha256": intent.source_sha256,
        "policy_sha256": intent.policy_sha256,
        "game_executable_sha256": intent.game_executable_sha256,
        "game_content_sha256": intent.game_content_sha256,
        "display_sha256": intent.display_sha256,
        "tools": intent.tools,
    })
}

/// Which factor each authorized source could take in this build; a study without factors runs each source as it is.
fn eligibility(intent: &ResearchIntentV1) -> Value {
    let dispositions = features::feature_dispositions();
    json!(
        intent
            .tools
            .iter()
            .map(|tool| {
                let factors: Vec<Value> = dispositions
                    .iter()
                    .filter(|(source, factor, _)| {
                        *source == tool.source && intent.factors.contains(factor)
                    })
                    .map(|(_, factor, disposition)| {
                        json!({ "factor": factor, "disposition": disposition })
                    })
                    .collect();
                json!({ "source": tool.source, "factors": factors })
            })
            .collect::<Vec<_>>()
    )
}

/// Writes the records of a study whose `intent.json` is already in `dir`, the manifest last.
pub(super) fn write(
    dir: &File,
    uid: u32,
    intent: &ResearchIntentV1,
    study: &ChildStudy,
) -> anyhow::Result<()> {
    let records = [
        design(intent, study)?,
        source_and_host(intent),
        serde_json::to_value(build_schedule(intent)?)?,
        eligibility(intent),
    ];
    for (name, record) in RECORDS.iter().skip(1).zip(records) {
        write_new(dir, name, &serde_json::to_vec(&record)?)?;
    }
    let digests = digests(dir, uid)?;
    write_new(dir, MANIFEST, &serde_json::to_vec(&digests)?)
}

fn digests(dir: &File, uid: u32) -> anyhow::Result<BTreeMap<String, String>> {
    RECORDS
        .iter()
        .map(|name| {
            let bytes = read_private(dir, name, uid)?;
            Ok(((*name).to_owned(), stutter_core::hash::sha256_hex(&bytes)))
        })
        .collect()
}

/// A study with a manifest must still hold exactly what it lists; one from before the records has none.
pub(super) fn check(dir: &File, uid: u32) -> anyhow::Result<()> {
    let manifest = match read_private(dir, MANIFEST, uid) {
        Ok(bytes) => bytes,
        Err(error) if is_absent(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    let listed: BTreeMap<String, String> = serde_json::from_slice(&manifest)?;
    anyhow::ensure!(
        listed == digests(dir, uid)?,
        "a study record does not match the study's manifest"
    );
    Ok(())
}

fn is_absent(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
    })
}

#[cfg(test)]
#[path = "study_records_tests.rs"]
mod tests;
