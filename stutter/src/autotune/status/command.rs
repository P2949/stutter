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
    let history_path = input.history_path.unwrap_or_else(|| {
        let own = default_autotune_history_path();
        let user = std::env::var("USER").unwrap_or_default();
        let chosen = newest_history(own, service_history_path(&user));
        // On stderr, so that `--json` stays one document.
        eprintln!("reading {}", chosen.display());
        chosen
    });
    let status = load_autotune_status(&history_path)?;

    if input.json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        print!("{}", render_autotune_status_text(&status));
    }

    Ok(())
}

/// Where the bounded service for `user` keeps its history: the unit template gives it a home of its own.
fn service_history_path(user: &str) -> Option<PathBuf> {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    (!user.is_empty() && user.chars().all(plain)).then(|| {
        PathBuf::from(format!(
            "/var/lib/stutter/autotune-{user}/.local/state/stutter/autotune/history.jsonl"
        ))
    })
}

/// Whichever history was written last. An operator asking about the service would otherwise be shown their own,
/// usually empty, home.
fn newest_history(own: PathBuf, service: Option<PathBuf>) -> PathBuf {
    let written = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
    };
    match service {
        Some(service) if written(&service) > written(&own) => service,
        _ => own,
    }
}

pub fn load_autotune_status(history_path: &Path) -> anyhow::Result<AutotuneStatus> {
    let daemon_state_path = daemon_state_path_for_history_path(history_path);
    // The snapshot is only written on faults and recovery: once ticks have moved the history on, it is old news.
    let modified = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
    };
    if daemon_state_path.exists() && modified(&daemon_state_path) >= modified(history_path) {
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

#[cfg(test)]
mod history_choice_tests {
    use super::*;

    #[test]
    fn the_history_written_last_is_read_and_an_unreadable_service_is_not() {
        let root = tempfile::tempdir().unwrap();
        let (own, service) = (root.path().join("own"), root.path().join("service"));
        assert_eq!(newest_history(own.clone(), Some(service.clone())), own);
        std::fs::write(&service, "").unwrap();
        assert_eq!(newest_history(own.clone(), Some(service.clone())), service);
        std::fs::write(&own, "").unwrap();
        let earlier = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&service)
            .unwrap()
            .set_modified(earlier)
            .unwrap();
        assert_eq!(newest_history(own.clone(), Some(service)), own);
        assert_eq!(newest_history(own.clone(), None), own);
    }

    #[test]
    fn a_snapshot_older_than_the_history_is_not_the_status() {
        let root = tempfile::tempdir().unwrap();
        let history = root.path().join("history.jsonl");
        let snapshot = daemon_state_path_for_history_path(&history);
        std::fs::write(&snapshot, "not a snapshot").unwrap();
        std::fs::write(&history, "").unwrap();
        let earlier = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        let age = |path: &Path| {
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(earlier).unwrap();
        };
        age(&snapshot);
        let status = load_autotune_status(&history).unwrap();
        assert!(!status.last_decision.contains("unusable"), "{status:?}");

        std::fs::write(&snapshot, "not a snapshot").unwrap();
        age(&history);
        let status = load_autotune_status(&history).unwrap();
        assert!(status.last_decision.contains("unusable"), "{status:?}");
    }

    #[test]
    fn a_user_name_that_is_not_one_path_part_names_no_service() {
        assert!(service_history_path("p2949").is_some());
        for user in ["", "..", "a/b"] {
            assert_eq!(service_history_path(user), None, "{user:?}");
        }
    }
}
