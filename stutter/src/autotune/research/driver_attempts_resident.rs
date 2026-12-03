//! The resident runtime's observation of each attempt, kept and sealed beside its study: the raw windows, the resident
//! observation G3 stands on and the paired runnable-latency record G5 stands on, each derived from what the runtime
//! counted and written only when its real verifier accepts it.

use anyhow::Context;

use super::{
    super::{
        child_study::{ChildStudy, Stage},
        report_store::write_new,
    },
    DriverStudyAttempts, STUDIES_DIR, dir_name, open_dir,
};

/// Records of games an action was applied to that left no completed attempt.
pub const UNSEALED_FILE: &str = "unsealed-action-provenance.json";
/// A controller history with transactions dropped from it: what is left, and how many are gone.
pub const EVICTED_FILE: &str = "controller-journal-evicted.json";

impl DriverStudyAttempts {
    /// Archive the controller's own journal records and the privileged worker's own audit events of the action this
    /// study ran, beside the study, in the formats the replay joins to the gate's receipts. Write-once; an action
    /// study that applied nothing has nothing to archive.
    pub(super) fn archive_provenance(
        &self,
        study: &ChildStudy,
        study_dir: &std::fs::File,
        evidence: &std::collections::BTreeMap<u32, super::super::report::AttemptEvidenceV1>,
    ) -> anyhow::Result<()> {
        use evidence_archive::cursor as export_cursor;

        use super::super::{controller_provenance, evidence_archive, worker_provenance};
        let (Some((archive, audit_path)), Some(_)) = (&self.provenance, study.stage.gated_action())
        else {
            return Ok(());
        };
        let processes = super::super::child_verify_rules::processes_of(evidence);
        let (records, evicted) = {
            let archive = archive
                .lock()
                .map_err(|_| anyhow::anyhow!("the controller journal archive is poisoned"))?;
            (
                archive.for_processes(&processes),
                archive.evicted_for(&processes),
            )
        };
        // With a start cursor recorded the copy is everything written since; without one, what the attempts' times cover.
        let start: Option<export_cursor::ExportCursor> = super::super::report_store::read_private(
            study_dir,
            export_cursor::START_FILE,
            self.parent.uid,
        )
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let mut end = None;
        let transactions = match &start {
            Some(start) => export_cursor::since(audit_path, start).map(|(records, last)| {
                end = Some(last);
                records
            }),
            None => evidence_archive::worker_transactions_for(audit_path, &processes),
        };
        // A worker export this process cannot read whole is a stated reason, never a silent absence: the action then has
        // no independent corroboration and does not qualify, and the report can say why.
        let unavailable = match (
            &transactions,
            evidence_archive::worker_audit_readable(audit_path),
        ) {
            (Err(why), _) => Some((*why).to_owned()),
            (_, Err(kind)) => Some(format!("{kind:?}")),
            _ => None,
        };
        if let Some(reason) = unavailable
            && !records.is_empty()
        {
            let note = serde_json::to_vec(&serde_json::json!({
                "reason": reason, "path": audit_path.display().to_string(),
            }))?;
            let _ = write_new(study_dir, "worker-transactions-unavailable.json", &note);
        }
        // A history with transactions dropped from it is not offered as the controller's journal: what is left is kept
        // under a name that says so, and the receipts that need the journal do not qualify.
        let journal = if evicted == 0 {
            (controller_provenance::FILE, serde_json::to_vec(&records)?)
        } else {
            let marked = serde_json::json!({ "evicted_transactions": evicted, "kept": records });
            (EVICTED_FILE, serde_json::to_vec(&marked)?)
        };
        let mut files = vec![journal];
        if let Ok(transactions) = &transactions {
            files.push((worker_provenance::FILE, serde_json::to_vec(transactions)?));
        }
        if let Some(end) = &end {
            files.push((export_cursor::END_FILE, serde_json::to_vec(end)?));
        }
        for (name, bytes) in files {
            if records.is_empty() && evicted == 0 {
                break;
            }
            let max = controller_provenance::MAX_BYTES;
            match super::super::report_store::write_new_bounded(study_dir, name, &bytes, max) {
                Ok(()) => {}
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) => {}
                Err(error) => return Err(error),
            }
        }
        self.archive_unsealed(study_dir, &processes)?;
        Ok(())
    }

    /// A study that ends without its ordinary outcome (cancellation, shutdown, a health stop) still keeps what the
    /// controller and worker recorded of the games it acted on.
    pub(super) fn preserve_provenance(&self) {
        let Some((digest, _)) = self.running.as_ref() else {
            return;
        };
        let name = digest.get(..16).unwrap_or(digest);
        let written = (|| -> anyhow::Result<()> {
            let studies = open_dir(&self.campaign, STUDIES_DIR)?;
            self.archive_unsealed(&open_dir(&studies, name)?, &[])
        })();
        if let Err(error) = written {
            log::warn!("action provenance of the interrupted study not kept: {error:#}");
        }
    }

    /// The controller's and the worker's records for games an action was applied to whose attempt left no completed
    /// evidence, kept apart from the accounts replay joins to receipts: they show what a failed attempt did and whether
    /// it was restored, and qualify nothing.
    pub(super) fn archive_unsealed(
        &self,
        study_dir: &std::fs::File,
        completed: &[super::super::child_verify::AttemptProcess],
    ) -> anyhow::Result<()> {
        use super::super::evidence_archive;
        let (Some((archive, audit_path)), Some(gate)) = (&self.provenance, &self.gate) else {
            return Ok(());
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let unsealed: Vec<_> = gate
            .lock()
            .map_err(|_| anyhow::anyhow!("the action gate is poisoned"))?
            .applied_to()
            .iter()
            .filter(|(target, _)| {
                !completed
                    .iter()
                    .any(|p| p.pid == target.pid && p.start_ticks == target.start_ticks)
            })
            .map(
                |&(target, applied)| super::super::child_verify::AttemptProcess {
                    slot: u32::MAX,
                    pid: target.pid,
                    start_ticks: target.start_ticks,
                    uid: target.uid,
                    started_unix: applied,
                    completed_unix: now.max(applied),
                },
            )
            .collect();
        if unsealed.is_empty() {
            return Ok(());
        }
        let records = archive
            .lock()
            .map_err(|_| anyhow::anyhow!("the controller journal archive is poisoned"))?
            .for_processes(&unsealed);
        let worker = evidence_archive::worker_transactions_for(audit_path, &unsealed);
        let note = serde_json::to_vec(&serde_json::json!({
            "processes": unsealed.iter().map(|p| serde_json::json!({
                "pid": p.pid.as_u32(), "start_ticks": p.start_ticks, "applied_unix": p.started_unix,
            })).collect::<Vec<_>>(),
            "controller": records,
            "worker": worker.as_ref().ok(),
            "worker_unavailable": worker.as_ref().err(),
        }))?;
        let max = super::super::controller_provenance::MAX_BYTES;
        match super::super::report_store::write_new_bounded(study_dir, UNSEALED_FILE, &note, max) {
            Err(error)
                if !error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
            {
                Err(error)
            }
            _ => Ok(()),
        }
    }

    /// The planner's own observation that justifies an abstention: for every completed attempt, how often the planner
    /// evaluated the game process and that it never offered the authorized action. Derived from the runtime's decision
    /// stream and written only when the real verifier accepts it for every completed attempt.
    pub(super) fn seal_planner_observation(
        &self,
        study: &ChildStudy,
        study_dir: &std::fs::File,
        windows: &[super::super::resident_observer::AttemptResident],
        evidence: &std::collections::BTreeMap<u32, super::super::report::AttemptEvidenceV1>,
    ) -> anyhow::Result<()> {
        use super::super::{ResearchAction, planner_observation};
        let Stage::Action(action) = study.stage else {
            return Ok(());
        };
        let processes = super::super::child_verify_rules::processes_of(evidence);
        let mut attempts = Vec::new();
        for process in &processes {
            let Some(window) = windows.iter().find(|w| {
                w.attempt == Some(process.slot)
                    && w.target.pid == process.pid
                    && w.target.start_ticks == process.start_ticks
            }) else {
                return Ok(());
            };
            let candidates = match action {
                ResearchAction::CpuAffinityProfile => window.affinity_candidates,
                ResearchAction::CgroupPlacement => window.cgroup_candidates,
            };
            let direct =
                window.cpu_samples > 0 && window.lost_events == 0 && window.invalid_intervals == 0;
            attempts.push(serde_json::json!({
                "slot": process.slot,
                "process": { "pid": process.pid, "start_ticks": process.start_ticks, "uid": process.uid },
                "start_unix": window.started_unix.max(process.started_unix),
                "end_unix": window.ended_unix.min(process.completed_unix),
                "evaluations": window.evaluations, "candidates": candidates,
                "denied": window.denied_evaluations,
                "lost": window.lost_events.saturating_add(window.invalid_intervals),
                "source_quality": if direct { "direct" } else { "derived" },
            }));
        }
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema": 1, "action": format!("{action:?}"), "attempts": attempts,
        }))?;
        if planner_observation::verify(&bytes, action, &processes).is_err() {
            return Ok(());
        }
        match write_new(study_dir, planner_observation::FILE, &bytes) {
            Ok(()) => Ok(()),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    #[cfg(test)]
    pub(crate) fn provenance_archive(
        &self,
    ) -> Option<super::super::evidence_archive::SharedJournalArchive> {
        self.provenance.as_ref().map(|(archive, _)| archive.clone())
    }

    /// Note where the worker's export stands before an action study's first attempt, so its copy can be shown to hold
    /// everything written since. An export that cannot be read now leaves no cursor and the study claims none.
    pub(super) fn mark_export_start(
        &self,
        study: &ChildStudy,
        study_dir: &std::fs::File,
    ) -> anyhow::Result<()> {
        use super::super::evidence_archive::cursor as export_cursor;
        let (Some((_, audit_path)), Some(_)) = (&self.provenance, study.stage.gated_action())
        else {
            return Ok(());
        };
        let Ok(cursor) = export_cursor::current(audit_path) else {
            return Ok(());
        };
        match write_new(
            study_dir,
            export_cursor::START_FILE,
            &serde_json::to_vec(&cursor)?,
        ) {
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_none_or(|io| io.kind() != std::io::ErrorKind::AlreadyExists) =>
            {
                Err(error)
            }
            _ => Ok(()),
        }
    }

    /// Archive the controller's and the worker's own records of an action beside its study.
    pub fn with_provenance(
        mut self,
        archive: super::super::evidence_archive::SharedJournalArchive,
        worker_audit: std::path::PathBuf,
    ) -> Self {
        self.provenance = Some((archive, worker_audit));
        self
    }

    /// Merge the kernel's witness of the attempt's game process into what was seen so far (read at most every few
    /// seconds), with the hashes of the tool's own two builds when the factor is told apart by content.
    pub(super) fn merge_witness(
        &mut self,
        factor: super::super::ResearchFactor,
        index: u32,
        treatment: super::super::Treatment,
        key: super::super::feature_proof::AttemptProcessKey,
        now: u64,
    ) {
        let stale = self
            .feature_witness
            .get(&index)
            .is_none_or(|seen| now >= seen.3 + 5);
        let watch = super::super::feature_proof::watched(factor);
        let Some(witness) = stale
            .then(|| (self.witness_of)(u32::from(key.0), &watch))
            .flatten()
        else {
            return;
        };
        let replacement = super::super::feature_proof::replacement_build(factor)
            .map(|build| self.host.tool_file_sha256(build));
        let builds = super::super::feature_proof::tool_builds(factor).map(|(on, off)| {
            (
                self.host.tool_file_sha256(on),
                self.host.tool_file_sha256(off),
            )
        });
        let first = !self.feature_witness.contains_key(&index);
        let seen =
            self.feature_witness
                .entry(index)
                .or_insert((treatment, key, Default::default(), now));
        // The merged witness is complete only if every scan that went into it was.
        seen.2.complete = (first || seen.2.complete) && witness.complete;
        seen.2.modules.extend(witness.modules);
        seen.2.devices.extend(witness.devices);
        seen.2.ancestors.extend(witness.ancestors);
        for (name, hashes) in witness.mapped {
            seen.2.mapped.entry(name).or_default().extend(hashes);
        }
        if let Some((on, off)) = builds {
            seen.2.tool_on_sha256 = on;
            seen.2.tool_off_sha256 = off;
        } else if let Some(build) = replacement {
            seen.2.tool_on_sha256 = build;
        }
        seen.3 = now;
    }

    /// Share the resident observer with the runtime: each attempt's observed window is kept beside its study.
    pub fn with_resident(
        mut self,
        resident: super::super::resident_observer::SharedResident,
    ) -> Self {
        self.resident = Some((resident, 0));
        self
    }

    /// Observe the attested game process of the running attempt: the runtime's interval and GPU events are counted
    /// against it from here on.
    pub(super) fn arm_resident(&mut self, now: u64) {
        if !self.host.scene_admits() {
            return;
        }
        let Some(target) = self.host.game_process() else {
            return;
        };
        let attempt = self.host.attempt_index();
        if let Some((resident, latest)) = self.resident.as_mut() {
            *latest = now;
            if let Ok(mut observer) = resident.lock() {
                observer.arm(target, attempt, now);
            }
        }
    }

    /// Keep every attempt's observed window beside the study as raw, immutable counters (write-once; a conflicting
    /// file means the windows cannot be recorded and the study simply has none).
    pub(super) fn record_resident(
        &self,
        study: &ChildStudy,
    ) -> anyhow::Result<Vec<super::super::resident_observer::AttemptResident>> {
        let Some((resident, latest)) = &self.resident else {
            return Ok(Vec::new());
        };
        let (windows, released) = {
            let mut observer = resident
                .lock()
                .map_err(|_| anyhow::anyhow!("the resident observer is poisoned"))?;
            (observer.freeze(*latest), observer.released())
        };
        if windows.is_empty() {
            return Ok(windows);
        }
        use super::super::resident_observer::archive;
        let studies = open_dir(&self.campaign, STUDIES_DIR)?;
        let dir = open_dir(&studies, dir_name(study))?;
        let uid = self.parent.uid;
        // The raw events behind the guard facts, then the windows: one bounded chunk per attempt and a digest manifest.
        let files = super::stream::archive_files(&dir, uid, released, &windows)?;
        // The bytes are reserved in the campaign's evidence budget before any of them is written.
        super::super::campaign_budget::ensure_room(&studies, &dir, &self.parent, &files)
            .context("resident windows not recorded")?;
        archive::write(&dir, uid, &files).context("resident windows not recorded")?;
        super::stream::remove_superseded(&dir, windows.len());
        resident
            .lock()
            .map_err(|_| anyhow::anyhow!("the resident observer is poisoned"))?
            .acknowledge(windows.len());
        Ok(windows)
    }

    /// The paired runnable-latency record G5 stands on, derived from the windows the runtime counted: each planned
    /// pair's off and on attempt as its canonical population (the part inside the attempt), the dropped events and any
    /// target change, and the guard facts read from the production objective-signal builder. Written only when the real
    /// verifier accepts it for every planned pair; anything less leaves no record and the action has no measurement.
    pub(super) fn seal_action_latency(
        &self,
        study: &ChildStudy,
        study_dir: &std::fs::File,
        intent: &super::super::ResearchIntentV1,
        windows: &[super::super::resident_observer::AttemptResident],
        evidence: &std::collections::BTreeMap<u32, super::super::report::AttemptEvidenceV1>,
    ) -> anyhow::Result<()> {
        use super::super::{
            action_latency, child_verify_rules::processes_of, treatment::treatments_of,
        };
        if !matches!(study.stage, Stage::Action(_)) || windows.is_empty() {
            return Ok(());
        }
        let Some(schedule) = treatments_of(intent).ok().flatten() else {
            return Ok(());
        };
        let processes = processes_of(evidence);
        // The gate's receipts say when the action was held in each treated attempt: the epochs are cut there.
        let receipts: Vec<serde_json::Value> = super::super::report_store::read_private(
            study_dir,
            "action-receipts.json",
            self.parent.uid,
        )
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
        let uid = self.parent.uid;
        let Some(bytes) =
            latency_document_with(&schedule, &processes, &receipts, windows, &|index| {
                super::stream::load_window(study_dir, uid, index)
            })
        else {
            return Ok(());
        };
        match write_new(study_dir, action_latency::FILE, &bytes) {
            Ok(()) => Ok(()),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// The sealed resident observation G3 stands on, derived from the windows the runtime counted and the facts the
    /// kernel and the frame source gave of each attempt: the cgroup the window opened with, the renderer binding the
    /// attempt's own telemetry receipt shows, and owners attributed by the game's own interval records. It is written
    /// only when the real verifier accepts it for every completed attempt; a campaign without it has no G3.
    pub(super) fn seal_resident_observation(
        &self,
        study_dir: &std::fs::File,
        windows: &[super::super::resident_observer::AttemptResident],
        evidence: &std::collections::BTreeMap<u32, super::super::report::AttemptEvidenceV1>,
        intent: &super::super::ResearchIntentV1,
    ) -> anyhow::Result<()> {
        use super::super::{
            child_verify_rules::processes_of,
            resident_observation,
            resident_observer::{AttemptResident, resident_entry},
        };
        let mut processes = processes_of(evidence);
        // A monitoring study's proven off attempts had no monitor to observe them (`child_verify_rules`).
        if let Some(off) = super::super::monitor_switch::off_slots_in(
            study_dir,
            self.parent.uid,
            &evidence.keys().copied().collect(),
            intent,
        ) {
            processes.retain(|process| !off.contains(&process.slot));
        }
        if windows.is_empty() || processes.is_empty() {
            return Ok(());
        }
        let telemetry: serde_json::Value = super::super::report_store::read_private(
            study_dir,
            "telemetry-receipts.json",
            self.parent.uid,
        )
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
        let mut entries = Vec::new();
        for process in &processes {
            let Some(window) = windows.iter().find(|window| {
                window.attempt == Some(process.slot)
                    && window.target.pid == process.pid
                    && window.target.start_ticks == process.start_ticks
            }) else {
                return Ok(());
            };
            let bound = telemetry.as_array().is_some_and(|receipts| {
                receipts.iter().any(|receipt| {
                    receipt["attempt"].as_u64() == Some(u64::from(process.slot))
                        && receipt["pid"].as_u64() == Some(u64::from(process.pid.as_u32()))
                        && receipt["start_ticks"].as_u64() == Some(process.start_ticks)
                        && receipt["source_bound_to_game"] == true
                        && receipt["source_healthy"] == true
                        && receipt["snapshots"].as_u64().unwrap_or(0) > 0
                })
            });
            // Without the optional frame provider the renderer is still authenticated by what the attempt itself proves: the
            // runtime this very process mapped is the arm's own (the GPU it used is checked from the window's samples).
            let bound = bound || renderer_authenticated_natively(evidence.get(&process.slot));
            // The observation covers the part of the window inside the attempt.
            let clamped = AttemptResident {
                started_unix: window.started_unix.max(process.started_unix),
                ended_unix: window.ended_unix.min(process.completed_unix),
                ..window.clone()
            };
            entries.push(resident_entry(
                &clamped,
                process,
                &window.cgroup,
                bound,
                window.cpu_samples > 0 && window.unattributed_intervals == 0,
                false,
            ));
        }
        let bytes = super::super::evidence_producers::resident_observation_document(entries);
        if resident_observation::verify(&bytes, &processes).is_err() {
            return Ok(());
        }
        match write_new(study_dir, resident_observation::FILE, &bytes) {
            Ok(()) => Ok(()),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}

/// The paired runnable-latency document an action study's collectors can seal from the attempts' own epochs and the
/// gate's receipts, or `None` when any pair lacks a treated interval, its epochs (a truncated window has none), the guard
/// facts or a population the real verifier accepts. Sealing and the tests that need a sealed record both use this.
pub(crate) fn latency_document(
    schedule: &[super::super::treatment::Treatment],
    processes: &[super::super::child_verify::AttemptProcess],
    receipts: &[serde_json::Value],
    windows: &[super::super::resident_observer::AttemptResident],
) -> Option<Vec<u8>> {
    latency_document_with(schedule, processes, receipts, windows, &|index| {
        windows
            .get(index)
            .map(|window| (window.guard_events.clone(), window.epochs.clone()))
    })
}

/// `latency_document` with the raw events and epochs of window `index` given by `load`, so a study's windows are read one
/// at a time from the archive and never all held at once.
pub(crate) fn latency_document_with(
    schedule: &[super::super::treatment::Treatment],
    processes: &[super::super::child_verify::AttemptProcess],
    receipts: &[serde_json::Value],
    windows: &[super::super::resident_observer::AttemptResident],
    load: &dyn Fn(
        usize,
    ) -> Option<(
        Vec<super::super::resident_observer::guard_events::GuardEvent>,
        Vec<super::super::action_epochs::Epoch>,
    )>,
) -> Option<Vec<u8>> {
    use super::super::{
        action_epochs, action_latency,
        evidence_producers::{
            LatencyWindowBuilder, WindowGuards, action_latency_document, latency_pair,
        },
        treatment::Treatment,
    };
    let window_json = |slot: u32, range: (u64, u64)| -> Option<serde_json::Value> {
        let process = processes.iter().find(|p| p.slot == slot)?;
        let (index, window) = windows.iter().enumerate().find(|(_, w)| {
            w.attempt == Some(slot)
                && w.target.pid == process.pid
                && w.target.start_ticks == process.start_ticks
        })?;
        if window.epochs_truncated || window.guard_events_truncated {
            return None;
        }
        let (events, epochs) = load(index)?;
        // The guard facts are over the same stretch as the population, from the attempt's own raw events.
        let guards = super::super::resident_observer::guard_events::guards_over(
            &events,
            window.target.pid.as_u32(),
            range.0,
            range.1,
        )?;
        // The population is the attempt's own epochs over the stretch the pair compares, not the whole attempt.
        let (buckets, max_ns, _) = action_epochs::population(&epochs, range.0, range.1)?;
        let mut builder = LatencyWindowBuilder::from_population(range.0, buckets, max_ns)?;
        builder.lost(window.lost_events.saturating_add(window.invalid_intervals));
        if window.target_changed {
            builder.target_changed();
        }
        Some(builder.finish(
            range.1,
            WindowGuards {
                foreground_p99_ms: guards.frame_p99_ms,
                foreground_samples: guards.frame_samples,
                foreground_over_5ms: guards.foreground_over_5ms,
                thermal_degraded: guards.thermal_degraded,
                thermal_throttle_count: guards.thermal_throttle_count,
                cpu_power_limited: guards.cpu_power_limited,
                gpu_power_limited: guards.gpu_power_limited,
            },
        ))
    };
    let mut pairs = Vec::new();
    for block in 0..schedule.len() / 2 {
        let (a, b) = (block as u32 * 2, block as u32 * 2 + 1);
        let (off, on) = if schedule[a as usize] == Treatment::Off {
            (a, b)
        } else {
            (b, a)
        };
        let (Some(off_process), Some(on_process)) = (
            processes.iter().find(|p| p.slot == off),
            processes.iter().find(|p| p.slot == on),
        ) else {
            continue;
        };
        // The interval the action was held in the On attempt, and the same offsets in the Off attempt.
        let treated = receipts
            .iter()
            .find(|receipt| {
                receipt["pid"].as_u64() == Some(u64::from(on_process.pid.as_u32()))
                    && receipt["start_ticks"].as_u64() == Some(on_process.start_ticks)
            })
            .and_then(action_epochs::treated_interval)?;
        let (on_range, off_range) =
            action_epochs::pair_ranges(treated, on_process.started_unix, off_process.started_unix);
        let (Some(off_window), Some(on_window)) =
            (window_json(off, off_range), window_json(on, on_range))
        else {
            return None;
        };
        // A pair measured under two different owner policies compares the policies, not the action.
        let host_of = |slot: u32| {
            windows
                .iter()
                .find(|w| w.attempt == Some(slot))
                .map(|w| &w.host_samples)
        };
        if let (Some(off_host), Some(on_host)) = (host_of(off), host_of(on))
            && !super::super::resident_observer::owner::same_policy(off_host, on_host)
        {
            return None;
        }
        pairs.push(latency_pair(
            (off_process, off_window),
            (on_process, on_window),
        ));
    }
    let bytes = action_latency_document(pairs);
    action_latency::verify(&bytes, schedule, processes).ok()?;
    Some(bytes)
}

/// Whether an attempt's own result authenticates the renderer without the frame provider: for a benchmark, it completed
/// for the attempt's process with the arm's own installation loaded; for a long session, what the game had mapped when the
/// route completed was that installation's complete runtime. Which GPU it rendered on is the observed window's to show
/// (one render node the game held open, with one adapter behind it).
pub(crate) fn renderer_authenticated_natively(
    evidence: Option<&super::super::report::AttemptEvidenceV1>,
) -> bool {
    evidence.is_some_and(|item| {
        let native = item.native_completion.as_deref().is_some_and(|native| {
            native.runtime_binding == Some(super::super::loaded_runtime::RuntimeBinding::Matched)
        });
        let long = item
            .long_session
            .as_ref()
            .and_then(|session| session.runtime.as_ref())
            .is_some_and(super::super::loaded_runtime::RuntimeWitness::matched);
        native || long
    })
}
