//! Runtime decision stream DTOs and stdout emission boundary.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
};

use serde::{Deserialize, Serialize};

use super::{
    decision_view::{data_quality_label, decision_label},
    planning::top_denied_reason_for_plan,
};
use crate::{
    actions::SafetyClass,
    autotune::{
        decision::AutotuneDecision,
        observation::AutotuneObservation,
        planner::{CandidateDenyReason, PlanResult, PlannerSummary},
        runtime::AutotuneRuntime,
    },
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AutotuneDecisionStreamEntry {
    pub unix_nanos: u128,
    pub phase: String,
    pub mode: String,
    pub focus_kind: Option<String>,
    pub focus_confidence: f32,
    pub target_root_pid: Option<u32>,
    pub active_target_count: usize,
    pub situation: String,
    pub situation_confidence: f32,
    pub situation_evidence: Vec<String>,
    pub situation_blockers: Vec<String>,
    pub protected_tasks_count: usize,
    pub candidate_count: usize,
    pub top_denied_reason: Option<String>,
    pub planner: Option<PlannerSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dry_run_plan_files: Vec<AutotuneDryRunPlanFileSummary>,
    /// Raw diagnostic score total emitted by the live stream.
    /// The alias keeps legacy stream/log consumers deserializable in tests and API clients.
    #[serde(alias = "diagnostic_score_total")]
    pub diagnostic_raw_score_total: u64,
    pub data_quality: String,
    pub data_quality_reason_codes: Vec<String>,
    pub decision: String,
    pub reason: String,
    /// Sensors stopped this session for costing more than they were admitted with: what they would have said is
    /// missing from every decision after that.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub probes_over_budget: Vec<String>,
    /// Read-only provenance/quality of an explicitly attached frame source. Older streams omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_source: Option<FrameSourceDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kpi_source: Option<crate::autotune::objective::source::KpiObservation>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FrameSourceDiagnostic {
    pub producer_pid: Option<u32>,
    pub producer_start_ticks: Option<u64>,
    pub file_owner_uid: Option<u32>,
    pub epoch: u64,
    pub window_frames: usize,
    pub oldest_elapsed_ms: Option<u64>,
    pub newest_elapsed_ms: Option<u64>,
    pub source_age_ms: Option<u64>,
    pub competing_targets: usize,
    pub dropped_frames: u64,
    pub unexplained_gaps: u64,
    /// None means unbounded/unknown, never zero.
    pub alignment_uncertainty_ms: Option<f64>,
    pub healthy: bool,
    pub attribution: Option<crate::telemetry::frame_source::Attribution>,
    pub primary_denial: Option<crate::telemetry::quality::QualityDenial>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutotuneDryRunPlanFileSummary {
    pub candidate_name: String,
    pub action_kind: String,
    pub path: PathBuf,
    pub affected_tasks: usize,
    pub safety_class: SafetyClass,
    pub eligible: bool,
    pub deny_reasons: Vec<CandidateDenyReason>,
}

pub(crate) fn emit_decision_stream_entry(
    entry: &AutotuneDecisionStreamEntry,
) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string(entry)?);
    Ok(())
}

impl AutotuneRuntime {
    pub(super) fn stream_entry_from_decision(
        &self,
        observation: &AutotuneObservation,
        decision: &AutotuneDecision,
        reason: String,
    ) -> AutotuneDecisionStreamEntry {
        AutotuneDecisionStreamEntry {
            unix_nanos: observation.now_unix_nanos,
            phase: format!("{:?}", self.controller.state.phase),
            mode: format!("{:?}", self.config.mode()),
            focus_kind: observation.focus_kind.map(|kind| format!("{kind:?}")),
            focus_confidence: observation.focus_confidence,
            target_root_pid: observation.target_root_pid,
            active_target_count: observation.active_target_count,
            situation: format!("{:?}", observation.primary_situation),
            situation_confidence: observation.situation.confidence,
            situation_evidence: observation
                .situation
                .evidence
                .iter()
                .take(5)
                .map(|evidence| {
                    format!(
                        "{}={} weight={:.2}",
                        evidence.signal, evidence.value, evidence.weight
                    )
                })
                .collect(),
            situation_blockers: observation
                .situation
                .blockers
                .iter()
                .map(|blocker| format!("{blocker:?}"))
                .collect(),
            protected_tasks_count: observation.protected_tasks.len(),
            candidate_count: self
                .last_plan_result
                .as_ref()
                .map(|plan| plan.evaluations.len())
                .unwrap_or(0),
            top_denied_reason: self
                .last_plan_result
                .as_ref()
                .and_then(top_denied_reason_for_plan),
            planner: self.last_plan_result.as_ref().map(PlanResult::summary),
            dry_run_plan_files: self.last_dry_run_plan_files.clone(),
            diagnostic_raw_score_total: observation.score.total,
            data_quality: data_quality_label(&observation.data_quality),
            data_quality_reason_codes: observation.data_quality.reason_code_strings(),
            decision: decision_label(decision),
            reason,
            frame_source: self.frame_source_diagnostic(),
            kpi_source: self.kpi_observation.clone(),
            probes_over_budget: self.sensor_hub.probes_over_budget(),
        }
    }

    fn frame_source_diagnostic(&self) -> Option<FrameSourceDiagnostic> {
        let status = self.frame_source.as_ref()?.lock().ok()?;
        let window = &self.controller.window;
        let quality = window.frame_stream();
        Some(FrameSourceDiagnostic {
            producer_pid: status.claim.producer_pid,
            producer_start_ticks: status.claim.producer_start_ticks,
            file_owner_uid: status.claim.file_owner_uid,
            epoch: self.frame_epoch,
            window_frames: window.frames().len(),
            oldest_elapsed_ms: window.frames().front().map(|frame| frame.elapsed_ms),
            newest_elapsed_ms: window.frames().back().map(|frame| frame.elapsed_ms),
            source_age_ms: status
                .last_frame_at
                .map(|at| u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX)),
            competing_targets: status.competing_targets,
            dropped_frames: status.dropped_frames,
            unexplained_gaps: status.unexplained_gaps,
            alignment_uncertainty_ms: status
                .alignment_uncertainty_ms
                .is_finite()
                .then_some(status.alignment_uncertainty_ms),
            healthy: status.healthy,
            attribution: quality.map(|quality| quality.attribution),
            primary_denial: quality.map_or(
                Some(crate::telemetry::quality::QualityDenial::NotValidatedDirect),
                |quality| quality.frame_primary_eligible().err(),
            ),
        })
    }

    pub(super) fn append_decision_log(
        &self,
        entry: &AutotuneDecisionStreamEntry,
    ) -> anyhow::Result<()> {
        let Some(path) = &self.config.decision_log else {
            return Ok(());
        };

        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let mut file = open_for_record(path)?;
        // One buffer per entry keeps records whole in the ordinary case; a crash can still cut one short, which the next
        // append ends and the reader reports.
        let mut line = serde_json::to_vec(entry)?;
        line.push(b'\n');
        file.write_all(&line)?;

        Ok(())
    }
}

/// Open the decision log to append one record. A record a crash cut short is ended first, so the next one is not glued to
/// the fragment and lost with it.
fn open_for_record(path: &std::path::Path) -> std::io::Result<fs::File> {
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    let length = file.metadata()?.len();
    if length > 0 {
        let mut last = [0];
        std::os::unix::fs::FileExt::read_exact_at(&file, &mut last, length - 1)?;
        if last != *b"\n" {
            file.write_all(b"\n")?;
        }
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_record_cut_short_does_not_take_the_next_one_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("decisions.jsonl");
        fs::write(&path, b"{\"cut").unwrap();
        open_for_record(&path).unwrap().write_all(b"{}\n").unwrap();
        open_for_record(&path).unwrap().write_all(b"{}\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{\"cut\n{}\n{}\n");
    }

    use super::*;

    fn stream_entry() -> AutotuneDecisionStreamEntry {
        AutotuneDecisionStreamEntry {
            unix_nanos: 123456,
            phase: "Observing".to_owned(),
            mode: "Observe".to_owned(),
            focus_kind: Some("Game".to_owned()),
            focus_confidence: 0.9,
            target_root_pid: Some(1234),
            active_target_count: 2,
            situation: "GameCpuSchedulerPressure".to_owned(),
            situation_confidence: 0.8,
            situation_evidence: Vec::new(),
            situation_blockers: Vec::new(),
            protected_tasks_count: 0,
            candidate_count: 0,
            top_denied_reason: None,
            planner: None,
            dry_run_plan_files: Vec::new(),
            diagnostic_raw_score_total: 143,
            data_quality: "High".to_owned(),
            data_quality_reason_codes: Vec::new(),
            decision: "observed".to_owned(),
            reason: "test entry".to_owned(),
            frame_source: None,
            kpi_source: None,
            probes_over_budget: Vec::new(),
        }
    }

    #[test]
    fn stream_entry_serializes_raw_score_total_name() {
        let json = serde_json::to_string(&stream_entry()).unwrap();

        assert!(json.contains("\"diagnostic_raw_score_total\":143"));
        assert!(!json.contains("diagnostic_score_total"));
    }

    #[test]
    fn stream_entry_accepts_legacy_diagnostic_score_total_name() {
        let json = r#"{
            "unix_nanos":123456,
            "phase":"Observing",
            "mode":"Observe",
            "focus_kind":"Game",
            "focus_confidence":0.9,
            "target_root_pid":1234,
            "active_target_count":2,
            "situation":"GameCpuSchedulerPressure",
            "situation_confidence":0.8,
            "situation_evidence":[],
            "situation_blockers":[],
            "protected_tasks_count":0,
            "candidate_count":0,
            "top_denied_reason":null,
            "planner":null,
            "diagnostic_score_total":143,
            "data_quality":"High",
            "data_quality_reason_codes":[],
            "decision":"observed",
            "reason":"legacy field name"
        }"#;

        let parsed: AutotuneDecisionStreamEntry = serde_json::from_str(json).unwrap();

        assert_eq!(parsed.diagnostic_raw_score_total, 143);
    }
}
