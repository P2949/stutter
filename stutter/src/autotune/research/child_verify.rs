//! Independent verification of the child studies of a finished campaign. Each child lives in
//! `studies/<digest>/` with the same layout as a campaign (`intent.json`, `journal/`, `evidence/`,
//! `report.json`), so it is verified the same way: the report must equal the deterministic function
//! of its sealed journal and evidence (`report_store::load_and_verify`), and every completed
//! attempt's native files must replay against their sealed records (`raw_verify`). On top of that a
//! child's intent must be the campaign's own intent with only its arms, budget and study binding
//! changed, so a child cannot smuggle in another tool, identity or policy. Read-only.

use std::{fs::File, os::fd::AsFd, path::PathBuf};

use serde::{Deserialize, Serialize};

use super::{
    ProtonSource, ResearchIntentV1, ResearchJournal,
    child_verify_rules::{
        FileState, action_receipts, attempt_count_matches, completed_attempts, missing_children,
        receipts_valid, resident_status, rule_matches_pilot, settlement_of, study_file,
        study_file_state,
    },
    driver::build_schedule,
    report_store::{load_and_verify, read_private},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChildVerification {
    /// The study directory (the first 16 hex of its study digest).
    pub study: String,
    /// The report is the deterministic function of the sealed records, and the intent is the
    /// campaign's own with only arms, budget and binding changed.
    pub reconstruction: bool,
    /// Every completed attempt's native files replayed against its sealed record.
    pub raw_files_verified: bool,
    /// Every completed attempt of the child ran under its own arm's Proton installation.
    pub runtime_matched: bool,
    pub problem: Option<String>,
    /// The child's own report, present only when it reconstructed from its sealed records: the
    /// parent's flat schedule is empty in funnel mode, so the comparison lives here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<serde_json::Value>,
    /// What the durable records show became of the study's action.
    pub settlement: super::action_coverage::Settlement,
    /// The action receipts an action child recorded beside its study (absent for other studies).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_receipts: Option<serde_json::Value>,
    /// An action child's runnable-latency result, reconstructed from its sealed paired record: the measured effect the
    /// final report carries (a long session has no native FPS to compare).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_latency_result: Option<serde_json::Value>,
    /// Prefix initialization cohort observed by the host; it does not establish shader-cache state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix_cohort: Option<serde_json::Value>,
    /// For a holdout child: whether it reproduced its confirmation (`replication`), by name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replication: Option<String>,
    /// What the resident runtime recorded of the game in each attempt (absent when none was kept).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telemetry_receipts: Option<serde_json::Value>,
    /// The journal slots of the attempts that completed (the child's sealed evidence), which each
    /// need exactly one eligible telemetry receipt.
    pub completed_attempts: Vec<u32>,
    /// The game process each completed attempt's sealed native completion names, which a telemetry
    /// receipt must be about. An attempt with no recorded process has nothing to be matched to.
    #[serde(default)]
    pub completed_processes: Vec<AttemptProcess>,
    /// The mandatory resident observation (`resident_observation`) of this child's completed attempts; `None` for a
    /// child that measured nothing (initialization).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resident: Option<Result<(), &'static str>>,
    /// What the child's results show of the profile's rendered resolution (confirmed, contradicted, unproven).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_graphics: Option<serde_json::Value>,
    /// What the child's files describe beside its result (`planner_observation::described`), never judged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub described: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptProcess {
    pub slot: u32,
    pub pid: stutter_core::ids::Pid,
    pub start_ticks: u64,
    pub uid: u32,
    /// The benchmark window the sealed native completion records, in whole unix seconds: the only
    /// frames that count toward a measurement are the ones inside it (not menus or loading screens).
    pub started_unix: u64,
    pub completed_unix: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChildrenVerification {
    pub children: Vec<ChildVerification>,
    /// Studies the ledger records as run (qualified, unqualified or failed) that have no directory.
    pub missing: Vec<String>,
    /// The cumulative budget replay found a problem (`campaign_budget::replay`); absent when it is clean.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_problem: Option<String>,
    /// Studies recorded as having no eligible build, with no directory, where selecting again
    /// from the sealed screen and pilot runs does not reach that finding.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unsupported_exclusions: Vec<String>,
}

impl ChildrenVerification {
    /// At least one child exists and every one reconstructed with its raw files verified.
    /// At least one child exists and every one's completed attempts matched their own arm's runtime.
    pub fn runtime_qualified(&self) -> bool {
        !self.children.is_empty() && self.children.iter().all(|child| child.runtime_matched)
    }

    /// (attempts whose receipt shows an eligible frame source bound to the game, attempts that have
    /// any receipt) over every verified child; `None` when no attempt has one, which means the
    /// optional direct-frame probe was not collected (not a failure, and not a pass either).
    /// G3's mandatory resident-observation status over every measuring child.
    pub fn resident_summary(&self) -> Result<(), &'static str> {
        super::child_verify_rules::resident_summary(&self.children)
    }

    pub fn telemetry_summary(&self) -> Option<(u32, u32)> {
        super::child_verify_rules::telemetry_summary(&self.children)
    }

    /// Whether every holdout child reproduced its confirmation: `Some(true)` when there is at least
    /// one holdout and all did, `Some(false)` when any contradicted it or reproduced nothing, and
    /// `None` when no holdout was run (that absence is its own blocker).
    pub fn holdout_replication(
        &self,
        planned: &[super::child_ledger::Disposition],
    ) -> Option<bool> {
        super::child_verify_rules::holdout_replication(&self.children, planned)
    }

    pub fn all_verified(&self) -> bool {
        !self.children.is_empty()
            && self.missing.is_empty()
            && self.budget_problem.is_none()
            && self.unsupported_exclusions.is_empty()
            && self
                .children
                .iter()
                .all(|child| child.reconstruction && child.raw_files_verified)
    }
}

/// The child's intent is exactly what `child_intent` derives for one planned study of the parent:
/// the study named by the directory (resolved by full digest from the parent's own plan), the
/// stage's own arm count and attempt budget (arms a subset of the campaign's tools), its frozen
/// confirmation rule only when the stage is a confirmation (and consistent), and nothing else
/// changed. The rule's agreement with its pilot's sealed runs is checked against the ledger.
pub(crate) fn derived_from(
    child: &ResearchIntentV1,
    parent: &ResearchIntentV1,
    name: &str,
) -> bool {
    use super::child_study::{Stage, StudyArms, plan};
    let Some(study) = plan(parent).ok().and_then(|studies| {
        studies
            .into_iter()
            .find(|s| s.study_sha256.get(..16) == Some(name))
    }) else {
        return false;
    };
    let bound = child.child_study_sha256.as_deref() == Some(study.study_sha256.as_str());
    let arms_ok = !child.tools.is_empty()
        && child.tools.iter().all(|tool| parent.tools.contains(tool))
        && match study.arms() {
            StudyArms::All => child.tools == parent.tools,
            StudyArms::Viable => child.tools.len() >= 2,
            StudyArms::Pair => child.tools.len() == 2,
            StudyArms::Single => child.tools.len() == 1,
            StudyArms::Listed => {
                let named: Vec<_> = child.tools.iter().map(|tool| tool.source).collect();
                named.len() == parent.prefix_init_arms.len()
                    && named
                        .iter()
                        .all(|arm| parent.prefix_init_arms.contains(arm))
            }
        };
    let rule_ok = match (study.stage, &child.confirmation_rule) {
        (Stage::Confirm | Stage::Holdout | Stage::MatchedCachyOs, Some(rule)) => {
            rule.is_consistent()
        }
        (Stage::Confirm | Stage::Holdout | Stage::MatchedCachyOs, None) => false,
        (_, Some(rule)) => {
            study.arms() == StudyArms::Single && rule.is_consistent() && rule.thermal_band.is_none()
        }
        (_, None) => true,
    };
    let mut rebuilt = child.clone();
    let Some(obligations) = super::fault_matrix::ObligationPlanV1::for_intent(parent).ok() else {
        return false;
    };
    let active_budget_ok =
        child.max_active_seconds == obligations.scientific_active_seconds(parent);
    let evidence_budget_ok =
        child.max_evidence_bytes == obligations.scientific_evidence_bytes(parent);
    rebuilt.tools = parent.tools.clone();
    rebuilt.max_attempts = parent.max_attempts;
    rebuilt.max_active_seconds = parent.max_active_seconds;
    rebuilt.max_evidence_bytes = parent.max_evidence_bytes;
    // The time limit is the study's own: the short limit, or the authorized long window.
    let attempt_seconds_ok =
        super::child_intent::attempt_seconds(parent, &study) == child.max_attempt_seconds;
    rebuilt.max_attempt_seconds = parent.max_attempt_seconds;
    rebuilt.child_study_sha256 = None;
    rebuilt.prefix_cohort = None;
    rebuilt.confirmation_rule = None;
    rebuilt.treatment = None;
    rebuilt.initialization = false;
    // The treatment is exactly the planned study's own, and only a within-source study has one.
    let treatment_ok = child.treatment == study.treatment_spec();
    bound
        && arms_ok
        && rule_ok
        && treatment_ok
        && attempt_seconds_ok
        && active_budget_ok
        && evidence_budget_ok
        && child.max_attempts
            == if matches!(study.stage, Stage::Pilot) {
                super::pilot_rule::pilot_attempts(child.tools.len() as u32)
            } else {
                study.min_attempts
            }
        && child.tools
            == parent
                .tools
                .iter()
                .filter(|tool| child.tools.contains(tool))
                .cloned()
                .collect::<Vec<_>>()
        && rebuilt == *parent
}

pub(crate) fn verify_child(
    dir: &File,
    name: &str,
    uid: u32,
    parent: &ResearchIntentV1,
    results_for: &dyn Fn(ProtonSource) -> PathBuf,
) -> anyhow::Result<(bool, serde_json::Value, bool)> {
    let child: ResearchIntentV1 = serde_json::from_slice(&read_private(dir, "intent.json", uid)?)?;
    anyhow::ensure!(
        derived_from(&child, parent, name),
        "the child intent is not the campaign's own intent with only its arms, budget and binding changed"
    );
    // Rebuild the report from the sealed journal and evidence and compare it to the stored one.
    let report = serde_json::to_value(load_and_verify(dir, uid)?)?;
    let journal = ResearchJournal::open(
        crate::syscall::openat_dir_nofollow(dir.as_fd(), "journal")?,
        uid,
        build_schedule(&child)?,
    )?;
    let evidence = File::from(crate::syscall::openat_dir_nofollow(
        dir.as_fd(),
        "evidence",
    )?);
    // A study that archived its raw files is replayed from its own copy, which no longer depends on a
    // results directory the campaign does not control; an older study is replayed from `results_for`.
    let records = journal.verify()?;
    // An initialization child measured nothing: it has no native files to replay and no runtime to match.
    let items = super::report_store::read_evidence(&evidence, uid)?;
    let nothing_measured =
        child.initialization && items.values().all(|item| item.native_completion.is_none());
    let long_session = !items.is_empty() && items.values().all(|item| item.long_session.is_some());
    // A long session runs under a Proton build too: every attempt must have shown that it was the arm's own.
    let long_runtime = long_session
        && items.values().all(|item| {
            item.long_session
                .as_ref()
                .and_then(|record| record.runtime.as_ref())
                .is_some_and(super::loaded_runtime::RuntimeWitness::matched)
        });
    let long = child
        .long_work_unit
        .as_ref()
        .map(|unit| (unit, child.max_attempt_seconds));
    // A native study archived its raw files: a missing archive never permits replay from an uncontrolled directory.
    let has_native = items.values().any(|item| item.native_completion.is_some());
    anyhow::ensure!(
        !has_native || super::raw_archive::exists(dir),
        "RawArchiveMissing: a study with native results has no archive of them"
    );
    let raw = if super::raw_archive::exists(dir) {
        super::raw_verify::verify_raw_evidence_for(
            &evidence,
            uid,
            &records,
            &|source| super::raw_archive::arm_root(dir, source),
            long,
        )?
    } else {
        super::raw_verify::verify_raw_evidence_for(&evidence, uid, &records, results_for, long)?
    }
    .passed()
        && super::raw_archive::captures_verified(dir, &evidence, uid)
        || nothing_measured;
    let bindings: Vec<_> = super::report_store::read_evidence(&evidence, uid)?
        .values()
        .filter_map(|item| item.native_completion.as_deref())
        .map(|native| native.runtime_binding)
        .collect();
    let runtime = nothing_measured
        || long_runtime
        || (!bindings.is_empty()
            && bindings
                .iter()
                .all(|binding| *binding == Some(super::loaded_runtime::RuntimeBinding::Matched)));
    Ok((raw, report, runtime))
}

/// Verify every child study under `campaign/studies`. A campaign without that directory has no
/// children (an empty result, which is not "verified"); an unexpected entry or an unreadable
/// child is a reported problem, never skipped.
pub fn verify_children(
    campaign: &File,
    uid: u32,
    parent: &ResearchIntentV1,
    results_for: &dyn Fn(ProtonSource) -> PathBuf,
) -> anyhow::Result<ChildrenVerification> {
    let studies = match crate::syscall::openat_dir_nofollow(campaign.as_fd(), "studies") {
        Ok(dir) => File::from(dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ChildrenVerification {
                children: Vec::new(),
                missing: missing_children(campaign, uid, parent, &[])?,
                budget_problem: None,
                unsupported_exclusions: super::child_verify_rules::unsupported_exclusions(
                    campaign, uid, parent,
                )?,
            });
        }
        Err(error) => return Err(error.into()),
    };
    let mut names = Vec::new();
    for entry in std::fs::read_dir(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&studies)
    ))? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    let rules = super::child_ledger::read_rules(campaign, uid, parent)?;
    let dispositions = super::child_ledger::read_dispositions(campaign, uid, parent)?;
    let counts = super::child_ledger::read_attempt_counts(campaign, uid, parent)?;
    let mut children = Vec::new();
    for name in names {
        let result = if super::child_verify_rules::valid_study_dir_name(&name) {
            crate::syscall::openat_dir_nofollow(studies.as_fd(), &name)
                .map(File::from)
                .map_err(anyhow::Error::from)
                .and_then(|dir| {
                    verify_child(&dir, &name, uid, parent, results_for)
                        .map(|checked| (dir, checked))
                })
                .and_then(|(dir, checked)| {
                    attempt_count_matches(&counts, &dispositions, &name, &checked.1)?;
                    let disposition = dispositions
                        .iter()
                        .find(|study| study.study_sha256.starts_with(&name))
                        .ok_or_else(|| anyhow::anyhow!("child is outside the frozen plan"))?;
                    super::child_judgement::verify_qualification(
                        &dir,
                        uid,
                        parent,
                        disposition,
                        &checked.1,
                        checked.0,
                        checked.2,
                    )?;
                    // A rule the ledger froze for this pilot must follow from the pilot's own runs.
                    rule_matches_pilot(&rules, &name, studies.as_fd(), uid)?;
                    study_checks(&rules, &dispositions, &name, &studies, uid, parent)?;
                    selection_check(
                        &rules,
                        &dispositions,
                        &name,
                        campaign,
                        &studies,
                        uid,
                        parent,
                    )?;
                    Ok(checked)
                })
        } else {
            Err(anyhow::anyhow!("unexpected entry in the studies directory"))
        };
        let receipts = action_receipts(&studies, &name, uid);
        let latency_result = super::child_verify_rules::valid_study_dir_name(&name)
            .then(|| crate::syscall::openat_dir_nofollow(studies.as_fd(), &name).ok())
            .flatten()
            .and_then(|dir| super::child_judgement::action_result_of_child(&File::from(dir), uid));
        let cohort = study_file(&studies, &name, uid, "prefix-cohort.json");
        let described = super::planner_observation::described(&studies, &name, uid);
        // Absent is "the optional probe did not run"; present but unreadable or not a list is corrupt evidence,
        // carried as a non-list so the summary counts it against the study instead of reading it as absent.
        let telemetry = match study_file_state(&studies, &name, uid, "telemetry-receipts.json") {
            FileState::Absent => None,
            FileState::Present(value) if value.is_array() => Some(value),
            _ => Some(serde_json::Value::String("InvalidTelemetryReceipts".into())),
        };
        let completed = completed_attempts(&studies, &name, uid);
        let processes = completed_processes(&studies, &name, uid);
        // A holdout is judged against its confirmation: a sound repetition that reaches another
        // conclusion is a contradiction, not a second pass.
        let replication = super::replication::replication_of(parent, &name, &|child| {
            study_file(&studies, child, uid, "report.json")
        })
        .map(|outcome| outcome.name().to_owned());
        let resident =
            (!processes.is_empty()).then(|| resident_status(&studies, &name, uid, &processes));
        let graphics = super::effective_graphics::of_child(&studies, &name, uid, &dispositions);
        let settlement = settlement_of(
            &studies,
            &name,
            uid,
            &dispositions,
            parent.uid,
            receipts.as_ref(),
        );
        children.push(match result {
            Ok((raw, report, runtime)) => ChildVerification {
                study: name,
                reconstruction: true,
                raw_files_verified: raw,
                runtime_matched: runtime,
                problem: None,
                report: Some(report),
                settlement,
                action_receipts: receipts,
                action_latency_result: latency_result,
                prefix_cohort: cohort,
                replication,
                telemetry_receipts: telemetry,
                resident,
                effective_graphics: graphics,
                described,
                completed_attempts: completed,
                completed_processes: processes,
            },
            Err(error) => ChildVerification {
                study: name,
                reconstruction: false,
                raw_files_verified: false,
                runtime_matched: false,
                problem: Some(format!("{error:#}")),
                report: None,
                settlement,
                action_receipts: None,
                action_latency_result: None,
                prefix_cohort: None,
                described: None,
                replication: None,
                telemetry_receipts: None,
                completed_attempts: Vec::new(),
                completed_processes: Vec::new(),
                resident: None,
                effective_graphics: None,
            },
        });
    }
    let present: Vec<String> = children.iter().map(|child| child.study.clone()).collect();
    Ok(ChildrenVerification {
        missing: missing_children(campaign, uid, parent, &present)?,
        unsupported_exclusions: super::child_verify_rules::unsupported_exclusions(
            campaign, uid, parent,
        )?,
        budget_problem: super::campaign_budget::replay(&studies, uid, parent, &counts)
            .or_else(|| super::fault_matrix::dedicated_slots::replay(campaign, uid, parent)),
        children,
    })
}

/// The game process each completed attempt's sealed native completion names.
fn completed_processes(studies: &File, name: &str, uid: u32) -> Vec<AttemptProcess> {
    let Ok(dir) = crate::syscall::openat_dir_nofollow(studies.as_fd(), name) else {
        return Vec::new();
    };
    let dir = File::from(dir);
    let Ok(evidence) = crate::syscall::openat_dir_nofollow(dir.as_fd(), "evidence") else {
        return Vec::new();
    };
    super::report_store::read_evidence(&File::from(evidence), uid)
        .map(|items| super::child_verify_rules::processes_of(&items))
        .unwrap_or_default()
}

/// What the child must additionally satisfy given the funnel's own record of it:
/// - a confirmation runs under exactly the rule its pilot froze (not merely a consistent one);
/// - a qualified action study carries valid, attributable restoration receipts.
fn study_checks(
    rules: &std::collections::BTreeMap<String, super::pilot_rule::FrozenConfirmationRule>,
    dispositions: &[super::child_ledger::Disposition],
    name: &str,
    studies: &File,
    uid: u32,
    parent: &ResearchIntentV1,
) -> anyhow::Result<()> {
    use super::child_study::{Stage, StudyResult};
    let Some(decided) = dispositions
        .iter()
        .find(|study| study.study_sha256.starts_with(name))
    else {
        return Ok(());
    };
    let dir = File::from(crate::syscall::openat_dir_nofollow(studies.as_fd(), name)?);
    let child: ResearchIntentV1 = serde_json::from_slice(&read_private(&dir, "intent.json", uid)?)?;
    // The prefix must be initialized for later studies. Its registry does not establish actual
    // shader-cache temperature, which remains a separate measurement question.
    if decided.result == Some(StudyResult::Qualified)
        && !matches!(decided.stage, Stage::Init | Stage::Screen)
    {
        anyhow::ensure!(
            child.prefix_cohort.as_deref() == Some("warm"),
            "ColdOrUnknownCohortNotComparable"
        );
    }
    super::child_verify_rules::treatment_rule_matches(rules, decided, &child, parent)?;
    match decided.stage {
        Stage::Screen | Stage::Pilot if decided.result == Some(StudyResult::Qualified) => {
            let report = load_and_verify(&dir, uid)?;
            let journal = ResearchJournal::open(
                crate::syscall::openat_dir_nofollow(dir.as_fd(), "journal")?,
                uid,
                build_schedule(&child)?,
            )?;
            let failures: Vec<_> = journal
                .verify()?
                .into_iter()
                .filter_map(|record| record.outcome.compatibility_failure().map(str::to_owned))
                .collect();
            let evidence = File::from(crate::syscall::openat_dir_nofollow(
                dir.as_fd(),
                "evidence",
            )?);
            let evidence = super::report_store::read_evidence(&evidence, uid)?;
            let (_, runs) = super::metric_plan::run_values(
                evidence
                    .values()
                    .filter_map(|item| item.native_completion.as_deref()),
            );
            let used = u32::try_from(report.attempts_sealed)?;
            let completed = u32::try_from(report.attempts_completed)?;
            let sufficient = if decided.stage == Stage::Screen {
                super::study_executor::screen_sufficient(
                    child.max_attempts,
                    used,
                    completed,
                    &runs,
                    &failures,
                )
            } else {
                let sources: Vec<_> = child.tools.iter().map(|tool| tool.source).collect();
                super::study_executor::pilot_sufficient(
                    child.max_attempts,
                    used,
                    completed,
                    &sources,
                    &runs,
                    &failures,
                )
            };
            anyhow::ensure!(sufficient, "ScreenOrPilotViabilityUnproven");
        }
        Stage::Confirm | Stage::Holdout => {
            let planned = super::child_study::plan(parent)?
                .into_iter()
                .find(|study| study.study_sha256 == decided.study_sha256)
                .ok_or_else(|| anyhow::anyhow!("the confirmation is not in the plan"))?;
            let frozen = planned
                .depends_on
                .iter()
                .find_map(|digest| rules.get(digest))
                .ok_or_else(|| anyhow::anyhow!("no pilot froze a rule for this confirmation"))?;
            anyhow::ensure!(
                child.confirmation_rule.as_ref() == Some(frozen),
                "the confirmation does not run under its pilot's frozen rule"
            );
        }
        Stage::MatchedCachyOs => {
            let planned = super::child_study::plan(parent)?
                .into_iter()
                .find(|study| study.study_sha256 == decided.study_sha256)
                .ok_or_else(|| anyhow::anyhow!("the matched CachyOS study is not in the plan"))?;
            let pilot = super::arm_selection::pilot_of(parent, &planned)?;
            let fps = super::arm_selection::pilot_fps_in_studies(studies, uid, &pilot)?;
            let ca_runs = fps
                .get(&super::ProtonSource::CachyOs)
                .ok_or_else(|| anyhow::anyhow!("missing CA pilot runs"))?;
            let c3_runs = fps
                .get(&super::ProtonSource::CachyOsV3)
                .ok_or_else(|| anyhow::anyhow!("missing C3 pilot runs"))?;
            let mut runs = Vec::new();
            for &val in ca_runs {
                runs.push((super::ProtonSource::CachyOs, val));
            }
            for &val in c3_runs {
                runs.push((super::ProtonSource::CachyOsV3, val));
            }
            let pilot = planned.depends_on.iter().find_map(|d| rules.get(d));
            let expected_rule = super::pilot_rule::matched_rule(&runs, pilot)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            anyhow::ensure!(
                child.confirmation_rule.as_ref() == Some(&expected_rule),
                "the matched CachyOS study does not run under its own frozen rule"
            );
        }
        Stage::Diagnosis(case) if decided.result == Some(StudyResult::Qualified) => {
            let treatments = super::treatment::treatments_of(&child)?
                .ok_or_else(|| anyhow::anyhow!("a diagnosis study has no treatment schedule"))?;
            let processes = completed_processes(studies, name, uid);
            super::oracle_cases::diagnosis_campaign::replay(
                &dir,
                uid,
                case,
                &processes,
                &treatments,
            )
            .map_err(|reason| anyhow::anyhow!("{reason}"))?;
        }
        Stage::Action(action) | Stage::PressureControl(action)
            if decided.result == Some(StudyResult::Qualified) =>
        {
            if matches!(decided.stage, Stage::PressureControl(_)) {
                // The studies directory's parent is the campaign, which recorded the binary it started with.
                let campaign =
                    crate::syscall::openat_dir_nofollow(studies.as_fd(), "..").map(File::from)?;
                let binary =
                    super::deploy_receipt::campaign_binary(&campaign, uid, &parent.source_sha256)
                        .ok_or_else(|| anyhow::anyhow!("CampaignBinaryNotRecorded"))?;
                super::pressure_control::replay(&dir, uid, parent, &binary)
                    .map_err(|reason| anyhow::anyhow!("{reason}"))?;
            }
            let receipts = action_receipts(studies, name, uid)
                .ok_or_else(|| anyhow::anyhow!("a qualified action study has no receipts"))?;
            receipts_valid(&receipts, action, parent.uid)?;
            // Each receipt must be about a completed attempt the schedule treated On, and every such
            // attempt must carry one: otherwise the comparison is of the controller's policy, not of
            // an applied action, and it is not reported as a qualified action study.
            let treatments = super::treatment::treatments_of(&child)?
                .ok_or_else(|| anyhow::anyhow!("an action study has no treatment schedule"))?;
            let processes = completed_processes(studies, name, uid);
            let coverage = super::action_coverage::attribute(&receipts, &processes, &treatments)
                .map_err(|reason| anyhow::anyhow!("{reason}"))?;
            anyhow::ensure!(
                coverage.applied_on_every_treated_attempt(),
                "ActionNotAppliedOnEveryTreatedAttempt: {} of {} treated attempts",
                coverage.on_applied,
                coverage.on_completed
            );
        }
        _ => {}
    }
    Ok(())
}

/// The builds the child runs are the ones its screen selects: a pure function of the screen's sealed
/// (and reconstructed) results, the campaign's tools and, for a feature, which builds have an
/// environment control for its factor. A merely authorized but wrongly chosen build is refused.
fn selection_check(
    rules: &std::collections::BTreeMap<String, super::pilot_rule::FrozenConfirmationRule>,
    dispositions: &[super::child_ledger::Disposition],
    name: &str,
    campaign: &File,
    studies: &File,
    uid: u32,
    parent: &ResearchIntentV1,
) -> anyhow::Result<()> {
    use super::child_study::Stage;
    let Some(decided) = dispositions
        .iter()
        .find(|study| study.study_sha256.starts_with(name))
    else {
        return Ok(());
    };
    let dir = File::from(crate::syscall::openat_dir_nofollow(studies.as_fd(), name)?);
    let child: ResearchIntentV1 = serde_json::from_slice(&read_private(&dir, "intent.json", uid)?)?;
    if !matches!(decided.stage, Stage::Init | Stage::Screen) {
        let planned = super::child_study::plan(parent)?
            .into_iter()
            .find(|study| study.study_sha256 == decided.study_sha256)
            .ok_or_else(|| anyhow::anyhow!("the study is not in the plan"))?;
        let fps = if decided.stage == Stage::Pilot {
            let screen = super::arm_selection::screen_of(parent, &planned)?;
            super::arm_selection::screen_fps(campaign, uid, &screen)?
        } else {
            let pilot = super::arm_selection::pilot_of(parent, &planned)?;
            super::arm_selection::pilot_fps(campaign, uid, &pilot)?
        };
        let rule = planned
            .depends_on
            .iter()
            .find_map(|digest| rules.get(digest))
            .cloned();
        let mut expected =
            super::funnel_driver::inputs_for_study(parent, &planned, &fps, rule)?.arms;
        let mut ran: Vec<_> = child.tools.iter().map(|tool| tool.source).collect();
        expected.sort();
        ran.sort();
        anyhow::ensure!(
            expected == ran,
            "the child does not run the builds its screen selects"
        );
    }
    Ok(())
}

#[cfg(test)]
#[path = "child_verify_tests.rs"]
mod tests;
