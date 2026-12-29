use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{
    history::{AutotuneHistoryEvent, ControllerPhase, read_autotune_history_events},
    status::{objective_change, render::normalized_decision},
};

#[derive(Clone, Debug)]
pub struct AutotuneReplayHistoryCommandInput {
    pub history_path: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReplayTimelineEntry {
    pub offset_seconds: u64,
    pub text: String,
}

pub fn autotune_replay_history_command(
    input: AutotuneReplayHistoryCommandInput,
) -> anyhow::Result<()> {
    let events = read_autotune_history_events(&input.history_path)?;
    let entries = replay_timeline_from_history_events(&events);

    if entries.is_empty() {
        println!(
            "no autotune history events found in {}",
            input.history_path.display()
        );
        return Ok(());
    }

    print!("{}", render_replay_timeline(&entries));
    Ok(())
}

pub fn replay_timeline_from_history_events(
    events: &[AutotuneHistoryEvent],
) -> Vec<ReplayTimelineEntry> {
    let mut sorted = events.to_vec();
    sorted.sort_by_key(|event| event.unix_nanos);

    let Some(first) = sorted.first() else {
        return Vec::new();
    };
    let start_unix_nanos = first.unix_nanos;
    let mut entries = Vec::new();

    for event in &sorted {
        let offset_seconds = event
            .unix_nanos
            .saturating_sub(start_unix_nanos)
            .checked_div(1_000_000_000)
            .unwrap_or(0)
            .min(u64::MAX as u128) as u64;

        for text in event_to_timeline_text(event) {
            push_deduped_entry(
                &mut entries,
                ReplayTimelineEntry {
                    offset_seconds,
                    text,
                },
            );
        }
    }

    entries
}

pub fn render_replay_timeline(entries: &[ReplayTimelineEntry]) -> String {
    let mut rendered = String::new();

    for entry in entries {
        rendered.push_str(&format!(
            "{} {}\n",
            format_offset(entry.offset_seconds),
            entry.text
        ));
    }

    rendered
}

fn event_to_timeline_text(event: &AutotuneHistoryEvent) -> Vec<String> {
    let mut out = Vec::new();
    let decision = normalized_decision(&event.decision.decision);
    let reason_lower = event.reason.clone().to_ascii_lowercase();

    if event.phase == ControllerPhase::Observing && reason_lower.contains("baseline") {
        out.push("observing baseline".to_owned());
    }

    if event.phase == ControllerPhase::Applying || decision == "candidate_started" {
        let candidate = candidate_name(event);
        out.push(format!("candidate {candidate} applied"));
    }

    if reason_lower.contains("washout complete") {
        out.push("washout complete".to_owned());
    }

    if is_improved_event(event)
        && let (Some(before), Some(after)) = (&event.score_before, &event.score_after)
    {
        out.push(improvement_text(
            event,
            before.score.total,
            after.score.total,
        ));
    }

    if is_kept_event(event) {
        out.push("kept candidate".to_owned());
    }

    if event.rollback_performed || decision == "candidate_reverted" {
        out.push("rolled back candidate".to_owned());
    }

    if reason_lower.contains("cooldown complete") {
        out.push("cooldown complete".to_owned());
    }

    if out.is_empty() {
        out.push(fallback_timeline_text(event));
    }

    out
}

/// A keep is decided by the candidate's objective; the score total only says it improved when that is the objective,
/// or when an older event without the evidence shows the total falling.
fn improvement_text(event: &AutotuneHistoryEvent, before: u64, after: u64) -> String {
    if let Some(change) = objective_change(event) {
        format!("candidate improved {change} (diagnostic score {before} → {after})")
    } else if after >= before {
        format!("diagnostic score {before} → {after}")
    } else {
        format!("candidate improved score {before} → {after}")
    }
}

fn fallback_timeline_text(event: &AutotuneHistoryEvent) -> String {
    let decision = humanize_decision(&event.decision.decision);
    if event.reason.clone().trim().is_empty() {
        decision
    } else {
        format!("{decision}: {}", event.reason.clone())
    }
}

fn candidate_name(event: &AutotuneHistoryEvent) -> String {
    event
        .decision
        .candidate_name
        .clone()
        .or_else(|| event.action_id.as_ref().map(|id| id.as_str().to_owned()))
        .unwrap_or_else(|| "unknown".to_owned())
}

fn is_improved_event(event: &AutotuneHistoryEvent) -> bool {
    // The keep point records the controller's decision to keep even when it then rolls the candidate back.
    if event.rollback_performed {
        return false;
    }

    if normalized_decision(&event.decision.decision) == "candidate_kept" {
        return true;
    }

    let reason = event.reason.clone().to_ascii_lowercase();
    reason.contains("improved")
}

fn is_kept_event(event: &AutotuneHistoryEvent) -> bool {
    if event.rollback_performed {
        return false;
    }
    normalized_decision(&event.decision.decision) == "candidate_kept" || {
        let reason = event.reason.to_ascii_lowercase();
        // "kept_action_no_longer_active" reports the loss of a kept action, not a new one.
        reason.contains("kept") && !reason.contains("kept_action")
    }
}

fn push_deduped_entry(entries: &mut Vec<ReplayTimelineEntry>, entry: ReplayTimelineEntry) {
    if entries
        .last()
        .map(|last| last.offset_seconds == entry.offset_seconds && last.text == entry.text)
        .unwrap_or(false)
    {
        return;
    }

    entries.push(entry);
}

fn format_offset(seconds: u64) -> String {
    let minutes = seconds / 60;
    let seconds = seconds % 60;
    format!("{minutes:02}:{seconds:02}")
}

fn humanize_decision(decision: &str) -> String {
    let mut out = String::new();

    for (idx, ch) in decision.chars().enumerate() {
        if idx > 0 && ch.is_uppercase() {
            out.push(' ');
        }
        out.push(ch.to_ascii_lowercase());
    }

    out
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Write};

    use super::*;
    use crate::{
        autotune::{
            comparison::ExperimentDataQuality,
            history::{
                AutotuneDecisionSummary, AutotuneMode, ObservationSummary, SituationKind,
                TargetIdentity,
            },
            objective::{ObjectiveComparisonInput, ObjectiveEvidence, ObjectiveKind},
            status::format_last_decision,
        },
        scorer::StutterScore,
    };

    fn temp_dir(name: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "stutter-autotune-history-replay-test-{name}-{}-{}",
            std::process::id(),
            crate::audit::unix_nanos_now()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn score(total: u64) -> crate::autotune::experiment::WindowScore {
        crate::autotune::experiment::WindowScore {
            started_unix_nanos: 100,
            finished_unix_nanos: 200,
            interval_count: 10,
            scored_samples: 100,
            scored_task_count: 2,
            score: StutterScore {
                total,
                ..StutterScore::default()
            },
        }
    }

    fn observation(diagnostic_raw_score_total: u64) -> ObservationSummary {
        ObservationSummary {
            target_present: true,
            active_target_count: 31,
            scored_task_count: 2,
            interval_count: 10,
            scored_samples: 100,
            diagnostic_raw_score_total,
            over_1ms: 0,
            over_2ms: 0,
            over_5ms: 0,
            frame_p99_ms: 12.0,
            frame_max_ms: 20.0,
            drop_counter_total: 0,
            data_quality: "High".to_owned(),
        }
    }

    fn target() -> TargetIdentity {
        TargetIdentity {
            root_pid: 1234,
            process_comm: "KingdomCome.exe".to_owned(),
            process_starttime_ticks: Some(99),
            exe_dev: Some(1),
            exe_ino: Some(2),
            active_task_count: 31,
        }
    }

    #[test]
    fn losing_a_kept_action_is_not_replayed_as_keeping_one() {
        let of = |decision: &str, reason: &str| {
            is_kept_event(&event(
                1,
                ControllerPhase::Observing,
                decision,
                None,
                reason,
            ))
        };
        assert!(of("candidate_kept", "improved"));
        assert!(of("noop", "kept after comparison"));
        assert!(!of(
            "noop",
            "kept_action_no_longer_active: accepted external mutation"
        ));
    }

    #[test]
    fn a_keep_that_was_rolled_back_is_neither_an_improvement_nor_a_keep() {
        let mut rolled_back = event(
            1,
            ControllerPhase::Observing,
            "candidate_kept",
            None,
            "candidate was not improved at keep point",
        );
        rolled_back.rollback_performed = true;
        assert!(!is_kept_event(&rolled_back));
        assert!(!is_improved_event(&rolled_back));
        assert_eq!(
            crate::autotune::status::render::format_last_decision(&rolled_back),
            "candidate_reverted, rollback performed"
        );
    }

    fn event(
        unix_seconds: u64,
        phase: ControllerPhase,
        decision: &str,
        candidate: Option<&str>,
        reason: &str,
    ) -> AutotuneHistoryEvent {
        AutotuneHistoryEvent {
            focus: None,
            schema_version: 1,
            unix_nanos: unix_seconds as u128 * 1_000_000_000,
            controller_id: "controller-1".to_owned(),
            phase,
            mode: AutotuneMode::ApplyLowRisk,
            target: Some(target()),
            situation: SituationKind::GameCpuSchedulerPressure,
            observation_summary: observation(301),
            decision: AutotuneDecisionSummary {
                decision: decision.to_owned(),
                candidate_name: candidate.map(str::to_owned),
                action_kind: Some("cpu_affinity_profile".to_owned()),
                safety_class: candidate.map(|_| crate::actions::SafetyClass::ReversibleLowRisk),
                eligible: true,
                rollback_policy: "rollback-on-exit".to_owned(),
            },
            experiment_id: Some("experiment-1".into()),
            action_id: candidate.map(|name| format!("cpu-affinity-profile:{name}").into()),
            score_before: None,
            score_after: None,
            planner: None,
            objective_evidence: None,
            rollback_performed: false,
            reason: reason.to_owned(),
        }
    }

    #[test]
    fn the_labels_the_runtime_writes_are_replayed_like_the_older_ones() {
        let at = |decision: &str| {
            event(
                10,
                ControllerPhase::Cooldown,
                decision,
                Some("game-main-suggested"),
                "decided",
            )
        };
        for (written, older) in [
            ("candidate_started", "StartExperiment"),
            ("candidate_kept", "KeepCurrent"),
            ("candidate_reverted", "Revert"),
        ] {
            let (written, older) = (at(written), at(older));
            assert_eq!(
                event_to_timeline_text(&written),
                event_to_timeline_text(&older)
            );
            assert_eq!(is_improved_event(&written), is_improved_event(&older));
            assert_eq!(is_kept_event(&written), is_kept_event(&older));
        }
        assert!(is_kept_event(&at("candidate_kept")));
    }

    #[test]
    fn timeline_matches_expected_autotune_flow() {
        let mut improved = event(
            70,
            ControllerPhase::Measuring,
            "KeepCurrent",
            Some("game-main-suggested"),
            "candidate improved by 26.94%; kept as current active profile",
        );
        improved.score_before = Some(score(412));
        improved.score_after = Some(score(301));

        let events = vec![
            event(
                0,
                ControllerPhase::Observing,
                "Noop",
                None,
                "observing baseline",
            ),
            event(
                30,
                ControllerPhase::Applying,
                "StartExperiment",
                Some("game-main-suggested"),
                "candidate applied",
            ),
            event(
                40,
                ControllerPhase::Measuring,
                "Noop",
                Some("game-main-suggested"),
                "washout complete",
            ),
            improved,
            event(
                71,
                ControllerPhase::Cooldown,
                "KeepCurrent",
                Some("game-main-suggested"),
                "kept candidate",
            ),
            event(
                131,
                ControllerPhase::Cooldown,
                "Noop",
                Some("game-main-suggested"),
                "cooldown complete",
            ),
        ];

        let timeline = replay_timeline_from_history_events(&events);
        let rendered = render_replay_timeline(&timeline);

        assert!(rendered.contains("00:00 observing baseline"));
        assert!(rendered.contains("00:30 candidate game-main-suggested applied"));
        assert!(rendered.contains("00:40 washout complete"));
        assert!(rendered.contains("01:10 candidate improved score 412 → 301"));
        assert!(rendered.contains("01:10 kept candidate"));
        assert!(rendered.contains("01:11 kept candidate"));
        assert!(rendered.contains("02:11 cooldown complete"));
    }

    #[test]
    fn a_keep_whose_score_total_rose_is_not_shown_as_an_improved_score() {
        let mut kept = event(
            0,
            ControllerPhase::Measuring,
            "candidate_kept",
            Some("renice"),
            "kept",
        );
        kept.score_before = Some(score(300));
        kept.score_after = Some(score(420));

        let rendered = render_replay_timeline(&replay_timeline_from_history_events(&[kept]));

        assert!(
            rendered.contains("diagnostic score 300 → 420"),
            "{rendered}"
        );
        assert!(!rendered.contains("improved score"), "{rendered}");
    }

    #[test]
    fn status_and_replay_state_what_the_deciding_objective_measured() {
        let mut kept = event(
            0,
            ControllerPhase::Measuring,
            "candidate_kept",
            Some("renice"),
            "kept",
        );
        kept.score_before = Some(score(300));
        kept.score_after = Some(score(420));
        let (before, after) = (score(300), score(420));
        kept.objective_evidence = Some(ObjectiveEvidence::compare(ObjectiveComparisonInput {
            objective: ObjectiveKind::GameRunnableLatency,
            baseline: &before,
            candidate: &after,
            baseline_signals: &Default::default(),
            candidate_signals: &Default::default(),
            data_quality: ExperimentDataQuality::High,
            target_disappeared: false,
        }));

        let status = format_last_decision(&kept);
        let replay = render_replay_timeline(&replay_timeline_from_history_events(&[kept]));

        assert!(
            status.starts_with("candidate_kept, GameRunnableLatency "),
            "{status}"
        );
        assert!(
            replay.contains("candidate improved GameRunnableLatency "),
            "{replay}"
        );
    }

    #[test]
    fn replay_sorts_events_by_unix_nanos_before_rendering() {
        let events = vec![
            event(
                30,
                ControllerPhase::Applying,
                "StartExperiment",
                Some("game-main-suggested"),
                "candidate applied",
            ),
            event(
                0,
                ControllerPhase::Observing,
                "Noop",
                None,
                "observing baseline",
            ),
        ];

        let rendered = render_replay_timeline(&replay_timeline_from_history_events(&events));

        let observing_index = rendered.find("00:00 observing baseline").unwrap();
        let applied_index = rendered
            .find("00:30 candidate game-main-suggested applied")
            .unwrap();
        assert!(observing_index < applied_index);
    }

    #[test]
    fn rollback_event_renders_rolled_back_candidate() {
        let mut rollback = event(
            90,
            ControllerPhase::Reverting,
            "Revert",
            Some("game-main-suggested"),
            "candidate regressed; rollback performed",
        );
        rollback.rollback_performed = true;

        let rendered = render_replay_timeline(&replay_timeline_from_history_events(&[rollback]));

        assert!(rendered.contains("00:00 rolled back candidate"));
    }

    #[test]
    fn fallback_renders_humanized_decision_and_reason() {
        let event = event(
            0,
            ControllerPhase::Planning,
            "Suggest",
            Some("game-main-suggested"),
            "scheduler pressure detected",
        );

        let rendered = render_replay_timeline(&replay_timeline_from_history_events(&[event]));

        assert!(rendered.contains("00:00 suggest: scheduler pressure detected"));
    }

    #[test]
    fn command_reads_jsonl_file_and_builds_timeline() {
        let dir = temp_dir("command");
        let path = dir.join("history.jsonl");
        let first = event(
            0,
            ControllerPhase::Observing,
            "Noop",
            None,
            "observing baseline",
        );
        let second = event(
            30,
            ControllerPhase::Applying,
            "StartExperiment",
            Some("game-main-suggested"),
            "candidate applied",
        );
        let mut file = fs::File::create(&path).unwrap();
        serde_json::to_writer(&mut file, &first).unwrap();
        file.write_all(b"\n").unwrap();
        serde_json::to_writer(&mut file, &second).unwrap();
        file.write_all(b"\n").unwrap();

        let events = read_autotune_history_events(&path).unwrap();
        let rendered = render_replay_timeline(&replay_timeline_from_history_events(&events));

        assert!(rendered.contains("00:00 observing baseline"));
        assert!(rendered.contains("00:30 candidate game-main-suggested applied"));

        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn empty_history_renders_no_entries() {
        let entries = replay_timeline_from_history_events(&[]);

        assert!(entries.is_empty());
        assert_eq!(render_replay_timeline(&entries), "");
    }
}
