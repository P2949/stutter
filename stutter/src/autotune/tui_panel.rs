use std::path::{Path, PathBuf};

use serde::Serialize;

use super::tui_panel_deadline::decision_in_seconds_from_event;
use crate::autotune::{
    controller_journal::{
        ControllerJournalRecord, default_controller_journal_path, read_controller_journal,
    },
    history::{AutotuneHistoryEvent, default_autotune_history_path, read_autotune_history_events},
    planner::PlannerSummary,
    status::{
        daemon_state_path_for_history_path, normalized_decision, rollback_available_from_events,
        snapshot_staleness,
    },
};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AutotuneTuiPanelSnapshot {
    pub mode: String,
    pub phase: String,
    pub current_profile: Option<String>,
    pub baseline_score: Option<u64>,
    pub candidate_score: Option<u64>,
    pub decision_in_seconds: Option<u64>,
    pub rollback_available: bool,
    pub history_path: PathBuf,
    pub journal_path: PathBuf,
    pub warning: Option<String>,
    pub planner_selected: Option<String>,
    pub planner_eligible: Vec<String>,
    pub planner_top_denied: Vec<String>,
    pub planner_grouped_denials: Vec<String>,
}

impl AutotuneTuiPanelSnapshot {
    pub fn unknown(history_path: PathBuf, journal_path: PathBuf) -> Self {
        Self {
            mode: "Unknown".to_owned(),
            phase: "Unknown".to_owned(),
            current_profile: None,
            baseline_score: None,
            candidate_score: None,
            decision_in_seconds: None,
            rollback_available: false,
            history_path,
            journal_path,
            warning: None,
            planner_selected: None,
            planner_eligible: Vec::new(),
            planner_top_denied: Vec::new(),
            planner_grouped_denials: Vec::new(),
        }
    }
}

pub fn load_default_autotune_tui_panel_snapshot() -> AutotuneTuiPanelSnapshot {
    let history_path = default_autotune_history_path();
    let journal_path = default_controller_journal_path();
    load_autotune_tui_panel_snapshot(&history_path, &journal_path)
}

pub fn load_autotune_tui_panel_snapshot(
    history_path: &Path,
    journal_path: &Path,
) -> AutotuneTuiPanelSnapshot {
    let mut warning = None;

    let history_events = match read_autotune_history_events(history_path) {
        Ok(events) => events,
        Err(err) => {
            warning = Some(format!(
                "failed to read autotune history {}: {err:#}",
                history_path.display()
            ));
            Vec::new()
        }
    };

    let journal_record = match read_controller_journal(journal_path) {
        Ok(record) => Some(record),
        Err(err) => {
            let message = format!(
                "failed to read autotune controller journal {}: {err:#}",
                journal_path.display()
            );
            warning = Some(match warning {
                Some(existing) => format!("{existing}; {message}"),
                None => message,
            });
            None
        }
    };

    let Some(last) = history_events.last() else {
        let mut snapshot = AutotuneTuiPanelSnapshot::unknown(
            history_path.to_path_buf(),
            journal_path.to_path_buf(),
        );
        snapshot.current_profile = current_profile_from_journal(journal_record.as_ref());
        snapshot.rollback_available = journal_record_has_active_rollback(journal_record.as_ref());
        let missing = format!("no autotune history at {}", history_path.display());
        snapshot.warning = warning.or(Some(missing));
        return snapshot;
    };

    // The history of a daemon that no longer runs says what it did, not what is happening.
    let stale = snapshot_staleness(&daemon_state_path_for_history_path(history_path))
        .or_else(|| snapshot_staleness(history_path));
    let phase = match stale {
        Some(stale) => format!("{:?} (stale: {stale})", last.phase),
        None => format!("{:?}", last.phase),
    };

    AutotuneTuiPanelSnapshot {
        mode: format!("{:?}", last.mode),
        phase,
        current_profile: current_profile_from_events(&history_events)
            .or_else(|| current_profile_from_journal(journal_record.as_ref())),
        baseline_score: latest_baseline_score(&history_events),
        candidate_score: latest_candidate_score(&history_events),
        decision_in_seconds: decision_in_seconds_from_event(last),
        rollback_available: rollback_available_from_events(&history_events)
            || journal_record_has_active_rollback(journal_record.as_ref()),
        history_path: history_path.to_path_buf(),
        journal_path: journal_path.to_path_buf(),
        warning,
        planner_selected: planner_selected_from_summary(last.planner.as_ref()),
        planner_eligible: planner_eligible_from_summary(last.planner.as_ref()),
        planner_top_denied: planner_top_denied_from_summary(last.planner.as_ref()),
        planner_grouped_denials: planner_grouped_denials_from_summary(last.planner.as_ref()),
    }
}

fn planner_selected_from_summary(planner: Option<&PlannerSummary>) -> Option<String> {
    planner
        .and_then(|planner| planner.selected.as_ref())
        .map(|selected| {
            format!(
                "{} {} objective={:?} confidence={:.3} evidence={} {}",
                selected.action_kind,
                selected.candidate_name,
                selected.objective,
                selected.confidence,
                format_planner_evidence(&selected.evidence),
                selected.objective.descriptor().summary()
            )
        })
}

fn planner_eligible_from_summary(planner: Option<&PlannerSummary>) -> Vec<String> {
    planner
        .map(|planner| {
            planner
                .eligible_candidates
                .iter()
                .map(|candidate| {
                    format!(
                        "{} {} objective={:?} confidence={:.3} evidence={}",
                        candidate.action_kind,
                        candidate.candidate_name,
                        candidate.objective,
                        candidate.confidence,
                        format_planner_evidence(&candidate.evidence)
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn planner_top_denied_from_summary(planner: Option<&PlannerSummary>) -> Vec<String> {
    planner
        .map(|planner| {
            planner
                .top_denied_candidates
                .iter()
                .map(|denied| {
                    format!(
                        "{} {} objective={:?} confidence={:.3} reasons={} evidence={}",
                        denied.action_kind,
                        denied.candidate_name,
                        denied.objective,
                        denied.confidence,
                        if denied.deny_reason_codes.is_empty() {
                            "none".to_owned()
                        } else {
                            denied.deny_reason_codes.join(",")
                        },
                        format_planner_evidence(&denied.evidence)
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn planner_grouped_denials_from_summary(planner: Option<&PlannerSummary>) -> Vec<String> {
    planner
        .map(|planner| {
            planner
                .grouped_denials
                .iter()
                .map(|denial| format!("{}={}", denial.reason_code, denial.count))
                .collect()
        })
        .unwrap_or_default()
}

fn format_planner_evidence(evidence: &[String]) -> String {
    if evidence.is_empty() {
        "none".to_owned()
    } else {
        evidence.join("|")
    }
}

fn current_profile_from_events(events: &[AutotuneHistoryEvent]) -> Option<String> {
    for event in events.iter().rev() {
        let decision = normalized_decision(&event.decision.decision);
        if event.rollback_performed || decision == "candidate_reverted" || decision == "restored" {
            return None;
        }
        // A suggestion, or an observation outside any experiment, put nothing in place.
        if decision == "suggested" || (decision == "observed" && event.experiment_id.is_none()) {
            continue;
        }

        if let Some(candidate) = event.decision.candidate_name.as_ref()
            && !candidate.trim().is_empty()
        {
            return Some(candidate.clone());
        }

        if let Some(candidate) =
            candidate_name_from_action_id(event.action_id.as_ref().map(|id| id.as_str()))
        {
            return Some(candidate);
        }
    }

    None
}

fn current_profile_from_journal(record: Option<&ControllerJournalRecord>) -> Option<String> {
    record
        .filter(|record| record.is_active_experiment_state())
        .and_then(|record| {
            candidate_name_from_action_id(record.action_id.as_ref().map(|id| id.as_str()))
        })
}

fn latest_baseline_score(events: &[AutotuneHistoryEvent]) -> Option<u64> {
    for event in events.iter().rev() {
        if let Some(score) = event.score_before.as_ref() {
            return Some(score.score.total);
        }
    }

    None
}

fn latest_candidate_score(events: &[AutotuneHistoryEvent]) -> Option<u64> {
    // Zero is a measured score: an older, worse total never stands in for it.
    events.last().map(|event| {
        event.score_after.as_ref().map_or(
            event.observation_summary.diagnostic_raw_score_total,
            |score| score.score.total,
        )
    })
}

fn journal_record_has_active_rollback(record: Option<&ControllerJournalRecord>) -> bool {
    record.is_some_and(|record| {
        record.is_active_experiment_state() && record.rollback_token().is_some()
    })
}

fn candidate_name_from_action_id(action_id: Option<&str>) -> Option<String> {
    action_id
        .and_then(|action_id| action_id.split_once(':').map(|(_, value)| value.to_owned()))
        .filter(|value| !value.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Write};

    use super::*;
    use crate::{
        actions::RollbackToken,
        autotune::{
            controller_journal::write_controller_journal_applied,
            history::{
                AutotuneDecisionSummary, AutotuneHistoryEvent, AutotuneMode, ControllerPhase,
                ObservationSummary, SituationKind, append_autotune_history_event,
            },
        },
        scorer::StutterScore,
    };

    fn temp_dir(name: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "stutter-autotune-tui-panel-test-{name}-{}-{}",
            std::process::id(),
            crate::audit::unix_nanos_now()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn observation(total: u64) -> ObservationSummary {
        ObservationSummary {
            target_present: true,
            active_target_count: 31,
            scored_task_count: 2,
            interval_count: 10,
            scored_samples: 100,
            diagnostic_raw_score_total: total,
            over_1ms: 0,
            over_2ms: 0,
            over_5ms: 0,
            frame_p99_ms: 12.0,
            frame_max_ms: 20.0,
            drop_counter_total: 0,
            data_quality: "High".to_owned(),
        }
    }

    fn score(total: u64) -> crate::autotune::experiment::WindowScore {
        crate::autotune::experiment::WindowScore {
            started_unix_nanos: 100_000_000_000,
            finished_unix_nanos: 130_000_000_000,
            interval_count: 10,
            scored_samples: 100,
            scored_task_count: 2,
            score: StutterScore {
                total,
                ..StutterScore::default()
            },
        }
    }

    pub(super) fn measuring_event() -> AutotuneHistoryEvent {
        AutotuneHistoryEvent {
            focus: None,
            schema_version: 1,
            unix_nanos: 118_000_000_000,
            controller_id: "controller-1".to_owned(),
            phase: ControllerPhase::Measuring,
            mode: AutotuneMode::ApplyLowRisk,
            target: None,
            situation: SituationKind::GameCpuSchedulerPressure,
            observation_summary: observation(330),
            decision: AutotuneDecisionSummary {
                decision: "Noop".to_owned(),
                candidate_name: Some("game-main-suggested".to_owned()),
                action_kind: Some("cpu_affinity_profile".to_owned()),
                safety_class: Some(crate::actions::SafetyClass::ReversibleLowRisk),
                eligible: true,
                rollback_policy: "rollback-on-exit".to_owned(),
            },
            experiment_id: Some("experiment-1".into()),
            action_id: Some("cpu-affinity-profile:game-main-suggested".into()),
            score_before: Some(score(412)),
            score_after: None,
            planner: None,
            objective_evidence: None,
            rollback_performed: false,
            reason: "candidate measurement window not complete: elapsed_ms=18000 required_ms=30000"
                .to_owned(),
        }
    }

    #[test]
    fn a_decision_with_no_recorded_deadline_has_none_and_a_recorded_one_is_exact() {
        let mut event = measuring_event();
        (event.score_before, event.reason) = (None, "not complete".to_owned());
        assert_eq!(decision_in_seconds_from_event(&event), None);
        event.reason = "elapsed_ms=18001 required_ms=30000".to_owned();
        assert_eq!(decision_in_seconds_from_event(&event), Some(12));
        // A score alone records no deadline.
        event.reason = String::new();
        assert_eq!(decision_in_seconds_from_event(&event), None);
    }

    #[test]
    fn snapshot_from_history_matches_panel_example() {
        let dir = temp_dir("history");
        let history_path = dir.join("history.jsonl");
        let journal_path = dir.join("controller_journal.json");

        append_autotune_history_event(&history_path, &measuring_event()).unwrap();

        let snapshot = load_autotune_tui_panel_snapshot(&history_path, &journal_path);

        assert_eq!(snapshot.mode, "ApplyLowRisk");
        assert_eq!(snapshot.phase, "Measuring");
        assert_eq!(
            snapshot.current_profile.as_deref(),
            Some("game-main-suggested")
        );
        assert_eq!(snapshot.baseline_score, Some(412));
        assert_eq!(snapshot.candidate_score, Some(330));
        assert_eq!(snapshot.decision_in_seconds, Some(12));
        assert!(snapshot.rollback_available);
        assert_eq!(snapshot.warning, None);

        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn applied_journal_sets_rollback_available_without_history() {
        let dir = temp_dir("journal");
        let history_path = dir.join("missing-history.jsonl");
        let journal_path = dir.join("controller_journal.json");

        write_controller_journal_applied(
            &journal_path,
            crate::autotune::experiment::ExperimentId::try_new("experiment-1").unwrap(),
            crate::actions::ActionId::try_new("cpu-affinity-profile:game-main-suggested").unwrap(),
            RollbackToken::CpuAffinityRestoreFile {
                path: dir.join("restore.json"),
                affected_tasks: 31,
                applied: Vec::new(),
            },
        )
        .unwrap();

        let snapshot = load_autotune_tui_panel_snapshot(&history_path, &journal_path);

        assert_eq!(
            (snapshot.mode.as_str(), snapshot.phase.as_str()),
            ("Unknown", "Unknown")
        );
        assert!(
            snapshot
                .warning
                .as_deref()
                .unwrap()
                .contains("no autotune history at")
        );
        assert_eq!(snapshot.phase, "Unknown");
        assert_eq!(
            snapshot.current_profile.as_deref(),
            Some("game-main-suggested")
        );
        assert!(snapshot.rollback_available);

        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn rollback_event_clears_profile_and_rollback_available() {
        let dir = temp_dir("rollback");
        let history_path = dir.join("history.jsonl");
        let journal_path = dir.join("controller_journal.json");
        let mut reverted = measuring_event();
        reverted.unix_nanos = 140_000_000_000;
        reverted.phase = ControllerPhase::Reverting;
        reverted.decision.decision = "Revert".to_owned();
        reverted.rollback_performed = true;
        reverted.reason = "rollback performed".to_owned();

        append_autotune_history_event(&history_path, &measuring_event()).unwrap();
        append_autotune_history_event(&history_path, &reverted).unwrap();

        let snapshot = load_autotune_tui_panel_snapshot(&history_path, &journal_path);

        assert_eq!(snapshot.current_profile, None);
        assert!(!snapshot.rollback_available);

        fs::remove_dir_all(dir).ok();
    }

    /// Status and the panel read one history: they must agree on whether anything is left to roll back, and the
    /// panel's current profile is the one status calls the active candidate or profile whenever status names one.
    #[test]
    fn status_and_the_panel_agree_on_what_is_applied_at_every_step_of_a_history() {
        let dir = temp_dir("agreement");
        let journal_path = dir.join("controller_journal.json");
        let step = |decision: &str, rolled_back: bool| {
            let mut event = measuring_event();
            event.decision.decision = decision.to_owned();
            event.rollback_performed = rolled_back;
            event
        };
        let mut suggested = step("suggested", false);
        suggested.experiment_id = None;
        for (name, events, applied) in [
            ("suggestion", vec![suggested], false),
            ("measuring", vec![measuring_event()], true),
            ("applied", vec![step("candidate_applied", false)], true),
            (
                "kept",
                vec![
                    step("candidate_applied", false),
                    step("candidate_kept", false),
                ],
                true,
            ),
            (
                "reverted",
                vec![step("candidate_applied", false), step("Revert", true)],
                false,
            ),
            (
                "restored",
                vec![step("candidate_kept", false), step("restored", false)],
                false,
            ),
        ] {
            let history_path = dir.join(format!("{name}.jsonl"));
            for event in &events {
                append_autotune_history_event(&history_path, event).unwrap();
            }
            let panel = load_autotune_tui_panel_snapshot(&history_path, &journal_path);
            let status =
                crate::autotune::status::status_from_history_events(history_path.clone(), &events);
            assert_eq!(panel.rollback_available, applied, "{name}");
            assert_eq!(status.rollback_available, applied, "{name}");
            let named = status.active_candidate.or(status.active_profile);
            if named.is_some() || !applied {
                assert_eq!(panel.current_profile, named, "{name}");
            }
        }
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn snapshot_includes_planner_summary_fields() {
        let dir = temp_dir("planner-summary-fields");
        let history_path = dir.join("history.jsonl");
        let journal_path = dir.join("controller_journal.json");
        let mut event = measuring_event();
        event.planner = Some(crate::autotune::planner::PlannerSummary {
            total_proposals: 2,
            eligible_proposals: 1,
            selected: Some(crate::autotune::planner::PlannerSelectedSummary {
                candidate_name: "game-main".to_owned(),
                action_kind: "cpu_affinity_profile".to_owned(),
                objective: crate::autotune::objective::ObjectiveKind::StutterScore,
                safety_class: crate::actions::SafetyClass::ReversibleLowRisk,
                confidence: 0.92,
                rank: Some(1),
                evidence: vec!["situation=GameFocused weight=0.95".to_owned()],
            }),
            eligible_candidates: vec![crate::autotune::planner::PlannerEvaluationSummary {
                candidate_name: "game-main".to_owned(),
                action_kind: "cpu_affinity_profile".to_owned(),
                provider: "profile".to_owned(),
                objective: crate::autotune::objective::ObjectiveKind::StutterScore,
                safety_class: crate::actions::SafetyClass::ReversibleLowRisk,
                effect_scope: crate::daemon_policy::ActionEffectScope::LocalProcessTree,
                confidence: 0.92,
                eligible: true,
                rank: Some(1),
                deny_reasons: Vec::new(),
                deny_reason_codes: Vec::new(),
                deny_messages: Vec::new(),
                dry_run_affected_tasks: Some(3),
                manual_only_reason: None,
                evidence: vec!["situation=GameFocused weight=0.95".to_owned()],
            }],
            top_denied_candidates: vec![crate::autotune::planner::PlannerEvaluationSummary {
                candidate_name: "nice-denied".to_owned(),
                action_kind: "nice".to_owned(),
                provider: "nice".to_owned(),
                objective: crate::autotune::objective::ObjectiveKind::DesktopInteractivity,
                safety_class: crate::actions::SafetyClass::ReversibleMediumRisk,
                effect_scope: crate::daemon_policy::ActionEffectScope::LocalProcessTree,
                confidence: 0.61,
                eligible: false,
                rank: Some(2),
                deny_reasons: vec![
                    crate::autotune::planner::CandidateDenyReason::CapabilityMissing,
                ],
                deny_reason_codes: vec!["capability_missing".to_owned()],
                deny_messages: vec!["missing nice capability".to_owned()],
                dry_run_affected_tasks: None,
                manual_only_reason: None,
                evidence: vec!["capability=nice weight=1.00".to_owned()],
            }],
            grouped_denials: vec![crate::autotune::planner::PlannerDenySummary {
                reason: crate::autotune::planner::CandidateDenyReason::CapabilityMissing,
                reason_code: "capability_missing".to_owned(),
                count: 1,
            }],
            missing_capabilities: Vec::new(),
            workload_blocked: Vec::new(),
            manual_only_suggestions: Vec::new(),
            no_action: None,
        });

        append_autotune_history_event(&history_path, &event).unwrap();

        let snapshot = load_autotune_tui_panel_snapshot(&history_path, &journal_path);

        assert_eq!(
            snapshot.planner_selected.as_deref(),
            Some(
                "cpu_affinity_profile game-main objective=StutterScore confidence=0.920 evidence=situation=GameFocused weight=0.95 primary_metric=normalized_score_per_sample quality=derived fallback=None maturity=Experimental"
            )
        );
        assert_eq!(
            snapshot.planner_eligible,
            vec![
                "cpu_affinity_profile game-main objective=StutterScore confidence=0.920 evidence=situation=GameFocused weight=0.95"
                    .to_owned()
            ]
        );
        assert_eq!(
            snapshot.planner_top_denied,
            vec![
                "nice nice-denied objective=DesktopInteractivity confidence=0.610 reasons=capability_missing evidence=capability=nice weight=1.00"
                    .to_owned()
            ]
        );
        assert_eq!(
            snapshot.planner_grouped_denials,
            vec!["capability_missing=1".to_owned()]
        );

        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn malformed_history_becomes_warning_snapshot() {
        let dir = temp_dir("malformed");
        let history_path = dir.join("history.jsonl");
        let journal_path = dir.join("controller_journal.json");

        let mut file = fs::File::create(&history_path).unwrap();
        file.write_all(b"{not-json}\n").unwrap();

        let snapshot = load_autotune_tui_panel_snapshot(&history_path, &journal_path);

        assert_eq!(snapshot.phase, "Unknown");
        assert!(
            snapshot
                .warning
                .unwrap()
                .contains("failed to read autotune history")
        );

        fs::remove_dir_all(dir).ok();
    }
}

#[cfg(test)]
mod derivation_tests {
    use super::*;

    fn event(decision: &str, experiment: bool, total: u64) -> AutotuneHistoryEvent {
        let mut event = tests::measuring_event();
        event.decision.decision = decision.to_owned();
        if !experiment {
            event.experiment_id = None;
        }
        event.observation_summary.diagnostic_raw_score_total = total;
        event
    }

    #[test]
    fn the_panel_names_only_what_is_in_place_and_keeps_a_zero_score() {
        let applied = event("candidate_applied", true, 40);
        assert!(current_profile_from_events(std::slice::from_ref(&applied)).is_some());
        for suggested in [event("Suggest", true, 40), event("Noop", false, 40)] {
            assert_eq!(current_profile_from_events(&[suggested]), None);
        }
        assert_eq!(
            current_profile_from_events(&[applied.clone(), event("Reverted", true, 40)]),
            None
        );
        assert_eq!(
            latest_candidate_score(&[applied, event("Noop", true, 0)]),
            Some(0)
        );
    }
}
