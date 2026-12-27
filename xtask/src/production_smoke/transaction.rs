//! Whether the transaction a case is about to interrupt is shown to be outstanding, and the one path from that
//! judgement to the signal (Audit 51 A51-01). Anything not shown leaves the service alone.
use std::path::{Component, Path};

use anyhow::Context;
use serde_json::Value;

/// What the evidence says about the applied transaction at the moment it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Judgement {
    Outstanding,
    /// The controller recorded a keep or revert.
    Resolved,
    /// Not shown either way, and why.
    NotShown(String),
}

/// The fixture and the threads of it the kernel shows on another CPU list, each by id and start time.
pub(super) struct Target<'a> {
    pub(super) pid: u32,
    pub(super) started: u64,
    pub(super) moved: &'a [(u32, u64)],
}

/// Whether exactly one unrestored token of this boot records every moved thread of the target. `restore_file` reads
/// the file an affinity token names; the worker's cgroup tokens carry their records.
pub(super) fn ledger_binds(
    ledger: &str,
    boot_id: &str,
    state_dir: &Path,
    target: &Target<'_>,
    restore_file: &dyn Fn(&Path) -> anyhow::Result<String>,
) -> anyhow::Result<bool> {
    if target.moved.is_empty() {
        return Ok(false);
    }
    let entries: Vec<Value> =
        serde_json::from_str(ledger).context("the token ledger is not JSON")?;
    let mut bound = 0_usize;
    for entry in &entries {
        if entry["restored"] == true || entry["boot_id"] != boot_id {
            continue;
        }
        let token = &entry["token"];
        let binds = match token["kind"].as_str() {
            Some("CgroupRestore") => cgroup_binds(token, target),
            Some("cpu-affinity-restore-file") => {
                // The plan the token was issued for names the process tree by id and start time.
                let plan = &entry["plan"]["plan_file"]["executable"]["plan"];
                plan["tree_pid"] == target.pid
                    && plan["tree_starttime_ticks"] == target.started
                    && affinity_binds(token, state_dir, target, restore_file)?
            }
            _ => false,
        };
        bound += usize::from(binds);
    }
    Ok(bound == 1)
}

fn cgroup_binds(token: &Value, target: &Target<'_>) -> bool {
    let Some(records) = token["records"].as_array() else {
        return false;
    };
    target.moved.iter().all(|(tid, started)| {
        records.iter().any(|record| {
            let identity = &record["identity"];
            identity["process_pid"] == target.pid
                && identity["tid"] == *tid
                && identity["starttime_ticks"] == *started
        })
    })
}

fn affinity_binds(
    token: &Value,
    state_dir: &Path,
    target: &Target<'_>,
    restore_file: &dyn Fn(&Path) -> anyhow::Result<String>,
) -> anyhow::Result<bool> {
    let path = Path::new(
        token["restore_path"]
            .as_str()
            .context("an affinity token names no restore file")?,
    );
    anyhow::ensure!(
        path.starts_with(state_dir)
            && path
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_))),
        "an affinity token names a restore file outside the worker's state: {}",
        path.display()
    );
    let state: Value = serde_json::from_str(&restore_file(path)?)
        .context("an affinity restore file is not JSON")?;
    // The affinity executor's own format, or a profile's.
    let records = state["records"]
        .as_array()
        .or_else(|| state["affinity_records"].as_array())
        .context("an affinity restore file has no records")?;
    Ok(target.moved.iter().all(|(tid, started)| {
        records.iter().any(|record| {
            record["process_pid"] == target.pid
                && record["tid"] == *tid
                && record["task_starttime_ticks"] == *started
        })
    }))
}

/// Sends the signal only for an outstanding transaction whose controller is still the instance it was judged under and
/// for which no keep or revert has appeared since. `resolved_since` is `None` when the history cannot say. The inner
/// error is why nothing was signalled.
pub(super) fn interrupt_if_shown(
    judged: &Judgement,
    same_instance: impl FnOnce() -> bool,
    resolved_since: impl FnOnce() -> Option<bool>,
    signal: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<Result<(), String>> {
    let refusal = match judged {
        Judgement::Outstanding if !same_instance() => {
            "the controller is no longer the instance the transaction was judged under".to_owned()
        }
        Judgement::Outstanding => match resolved_since() {
            Some(false) => {
                signal()?;
                return Ok(Ok(()));
            }
            Some(true) => "the transaction was resolved before the signal".to_owned(),
            None => "the history cannot show that the transaction is unresolved".to_owned(),
        },
        Judgement::Resolved => "the transaction was already resolved".to_owned(),
        Judgement::NotShown(why) => why.clone(),
    };
    Ok(Err(refusal))
}
