use std::path::{Path, PathBuf};

use super::{
    daemon::status_from_daemon_state,
    history::status_from_history_events,
    model::{AutotuneStatus, AutotuneStatusCommandInput, StatusKeptAction},
    render::render_autotune_status_text,
};
use crate::{
    autotune::{
        history::{default_autotune_history_path, read_autotune_history_events},
        kept_ledger::{kept_ledger_path, read_kept_ledger},
        runtime::daemon_state::daemon_profile_action_kind_and_safety_class,
    },
    daemon::{
        state::{default_daemon_state_snapshot_path, load_daemon_state},
        state_writer::snapshot_writer,
    },
};

pub fn daemon_state_path_for_history_path(history_path: &Path) -> PathBuf {
    history_path
        .parent()
        .map(|parent| parent.join("daemon_state.json"))
        .unwrap_or_else(default_daemon_state_snapshot_path)
}

pub fn autotune_status_command(input: AutotuneStatusCommandInput) -> anyhow::Result<()> {
    let history_path = input
        .history_path
        .unwrap_or_else(default_autotune_history_path);
    let status = load_autotune_status(&history_path)?;

    if input.json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        print!("{}", render_autotune_status_text(&status));
    }

    Ok(())
}

pub fn load_autotune_status(history_path: &Path) -> anyhow::Result<AutotuneStatus> {
    let daemon_state_path = daemon_state_path_for_history_path(history_path);
    if daemon_state_path.exists() {
        let state = match load_daemon_state(&daemon_state_path) {
            Ok(state) => state,
            // A snapshot this build cannot read (another schema, a torn file) is not a status:
            // say so and show what the history holds.
            Err(error) => {
                let events = read_autotune_history_events(history_path)?;
                let mut status = status_from_history_events(history_path.to_path_buf(), &events);
                status.last_decision = format!(
                    "daemon state snapshot {} is unusable ({error:#}); showing the history instead: {}",
                    daemon_state_path.display(),
                    status.last_decision
                );
                mark_stale(&mut status, history_path);
                status.kept_actions = kept_actions_from_ledger(&kept_ledger_path(history_path))?;
                return Ok(status);
            }
        };
        let stale = snapshot_staleness(&daemon_state_path);
        let mut status = status_from_daemon_state(daemon_state_path, &state);
        status.kept_actions = kept_actions_from_ledger(&kept_ledger_path(history_path))?;
        if let Some(stale) = stale {
            status.phase = format!("{} (stale: {stale})", status.phase);
        }
        return Ok(status);
    }

    let events = read_autotune_history_events(history_path)?;
    let mut status = status_from_history_events(history_path.to_path_buf(), &events);
    mark_stale(&mut status, history_path);
    status.kept_actions = kept_actions_from_ledger(&kept_ledger_path(history_path))?;
    Ok(status)
}

/// A history last written before this boot says what an earlier daemon did.
fn mark_stale(status: &mut AutotuneStatus, history_path: &Path) {
    if written_before_this_boot(history_path) {
        status.phase = format!("{} (stale: written before this boot)", status.phase);
    }
}

/// Why a state snapshot no longer describes a running daemon, if it does not.
pub(crate) fn snapshot_staleness(path: &Path) -> Option<&'static str> {
    if written_before_this_boot(path) {
        Some("written before this boot")
    } else if snapshot_writer(path).is_some_and(|writer| writer.has_exited(Path::new("/proc"))) {
        Some("its writer has exited")
    } else {
        None
    }
}

/// What is in place now is what the ledger holds: the snapshot's candidate memory also lists
/// results that have since been released.
fn kept_actions_from_ledger(path: &Path) -> anyhow::Result<Vec<StatusKeptAction>> {
    let entries = read_kept_ledger(path)?.entries;
    let boot = stutter_core::boot::current_boot_id().ok();
    Ok(entries
        .into_iter()
        .map(|entry| {
            let (action_kind, derived_class) =
                daemon_profile_action_kind_and_safety_class(entry.action_id.as_str());
            let doubt = if entry.restore_acknowledged {
                Some("restore sent but never verified")
            } else if entry.boot_id != boot {
                Some("recorded before this boot")
            } else {
                None
            };
            StatusKeptAction {
                doubt: doubt.map(str::to_owned),
                candidate_name: entry.candidate,
                action_id: entry.action_id,
                action_kind,
                safety_class: format!("{:?}", entry.safety_class.unwrap_or(derived_class)),
                kept_unix_nanos: entry.kept_unix_nanos,
            }
        })
        .collect())
}

/// A snapshot older than the running kernel describes a daemon that no longer exists.
fn written_before_this_boot(path: &Path) -> bool {
    let written = std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok());
    let booted = std::fs::read_to_string("/proc/stat").ok().and_then(|stat| {
        stat.lines()
            .find_map(|line| line.strip_prefix("btime ")?.trim().parse::<u64>().ok())
    });
    matches!((written, booted), (Some(written), Some(booted)) if written.as_secs() < booted)
}
