//! Outside work measured beside an action experiment (PLAN G5's outside-work guardrail). When the intent names a
//! compiler, every attempt of an action study runs one unpinned fixed-work compile of the campaign's own, untreated and
//! treated alike, and keeps how many units it finished and for how long. The owner's rule (2026-12-30): a compile more
//! than a quarter slower while the action was held was starved by it. A rate that could not be measured over the held
//! interval gives no verdict, never a pass.

use std::{fs::File, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::autotune::research::{
    Treatment,
    child_study::{ChildStudy, Stage},
    driver_attempts::{DriverStudyAttempts, STUDIES_DIR, dir_name, open_dir},
    oracle_cases::diagnosis_case::compile_load,
    pressure_control::owned_load::{COMPILE_MAX_SECONDS, OwnedLoad},
    report_store::{read_private, write_new},
};

pub(crate) const FILE: &str = "outside-work.json";
const DIR: &str = "outside-compile";
/// One worker: enough to be real work, the least that disturbs what is being compared.
const WORKERS: usize = 1;
/// A campaign attempt cannot run longer than this load bound; allow endpoints as well.
const MAX_PROGRESS_SAMPLES: usize = COMPILE_MAX_SECONDS as usize + 2;
/// The slack between a compile's own deadline and the last time it was seen running.
const END_SLACK_SECONDS: u64 = 5;
/// The name the report states the rule under.
pub(crate) const COMPILE_THRESHOLD: &str = "CompileSlowdownAtMost25Percent";
const MAX_SLOWDOWN: f64 = 0.25;
/// The least held time each side of a pair must have been watched for its rate to stand for the pair.
pub(crate) const MIN_EXPOSURE_SECONDS: u64 = 30;
/// What the report can say of the compile beside a study. The intent not naming one is said in so many words: a record
/// that is simply not there is never read as that.
pub(crate) const STATES: [&str; 9] = [
    "NotNamed",
    "Missing",
    "Corrupt",
    "Refused",
    "Incomplete",
    "Unknown",
    "Within",
    "Starved",
    "Failed",
];

/// Whether a compile bounded to `bound` seconds died: it was not running `elapsed` seconds after it started, well
/// before its own deadline.
fn died(running: bool, elapsed: u64, bound: u64) -> bool {
    !running && elapsed.saturating_add(END_SLACK_SECONDS) < bound
}

fn compile_verdict(off: Option<f64>, on: Option<f64>) -> Option<&'static str> {
    let (off, on) = (off.filter(|rate| *rate > 0.0)?, on?);
    Some(if on < off * (1.0 - MAX_SLOWDOWN) {
        "Starved"
    } else {
        "Within"
    })
}

/// A cumulative completed-work observation in the same whole-second domain as action receipts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProgressSample {
    pub at_unix: u64,
    pub units: u64,
}

/// One attempt's outside work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AttemptWork {
    pub slot: u32,
    /// Which scheduled try of the slot this was, from the driver's active attempt.
    #[serde(default)]
    pub try_number: u32,
    pub treatment: Treatment,
    pub units: u64,
    /// How long the attempt ran, which the load need not have.
    pub seconds: u64,
    /// How long the load itself lived: until it was last seen running, or the attempt's end. Absent in a record made
    /// before it was kept, which then states no rate.
    #[serde(default)]
    pub load_seconds: Option<u64>,
    /// The load had ended before the attempt did.
    #[serde(default)]
    pub early_exit: bool,
    /// When the load started (the driver's clock, unix seconds) and the game process of the attempt it ran beside, so the
    /// load's life can be set against the exact interval the action was held for that very process.
    #[serde(default)]
    pub started_unix: Option<u64>,
    #[serde(default)]
    pub target: Option<(u32, u64)>,
    /// Full bounded progress history; absent or invalid history cannot support an exposure rate.
    #[serde(default)]
    pub progress: Vec<ProgressSample>,
    #[serde(default)]
    pub progress_valid: bool,
    /// Why no compile ran beside this attempt, where one was named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

struct Running {
    study: String,
    slot: u32,
    try_number: u32,
    treatment: Treatment,
    target: Option<(u32, u64)>,
    started: u64,
    /// When the load was first seen to have ended, if it did before the attempt.
    ended: Option<u64>,
    /// The seconds it was started to run for.
    bound: u64,
    load: OwnedLoad,
    dir: PathBuf,
    progress: Vec<ProgressSample>,
    progress_valid: bool,
}

fn observe_progress(
    progress: &mut Vec<ProgressSample>,
    valid: &mut bool,
    at_unix: u64,
    units: u64,
) {
    if let Some(last) = progress.last_mut() {
        if at_unix < last.at_unix || units < last.units {
            *valid = false;
            return;
        }
        if at_unix == last.at_unix {
            last.units = units;
            return;
        }
    }
    if progress.len() >= MAX_PROGRESS_SAMPLES {
        *valid = false;
        return;
    }
    progress.push(ProgressSample { at_unix, units });
}

/// One look at the running load. Once it has been seen to have ended there is no more work to watch, however long the
/// attempt goes on.
fn sample(
    progress: &mut Vec<ProgressSample>,
    valid: &mut bool,
    ended: &mut Option<u64>,
    now: u64,
    units: u64,
    alive: bool,
) {
    if ended.is_some() {
        return;
    }
    observe_progress(progress, valid, now, units);
    if !alive {
        *ended = Some(now);
    }
}

/// Completed-work deltas whose full observation interval lies inside the supplied window.
fn progress_inside(
    progress: &[ProgressSample],
    valid: bool,
    from: u64,
    until: u64,
) -> Option<(u64, u64)> {
    if !valid || from >= until || progress.len() < 2 {
        return None;
    }
    let mut units = 0u64;
    let mut seconds = 0u64;
    for pair in progress.windows(2) {
        let [before, after] = pair else { return None };
        if after.at_unix <= before.at_unix || after.units < before.units {
            return None;
        }
        if before.at_unix >= from && after.at_unix <= until {
            units = units.checked_add(after.units - before.units)?;
            seconds = seconds.checked_add(after.at_unix - before.at_unix)?;
        }
    }
    (seconds > 0).then_some((units, seconds))
}

fn write_once(dir: &File, uid: u32, bytes: &[u8]) -> anyhow::Result<()> {
    match write_new(dir, FILE, bytes) {
        Ok(()) => Ok(()),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
        {
            anyhow::ensure!(
                read_private(dir, FILE, uid)? == bytes,
                "outside-work record differs from its existing write"
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[derive(Default)]
pub(in crate::autotune::research::driver_attempts) struct OutsideRun {
    running: Option<Running>,
    study: String,
    rows: Vec<AttemptWork>,
}

impl OutsideRun {
    pub(super) fn abandon(&mut self) {
        if let Some(running) = self.running.take() {
            drop(running.load);
            let _ = std::fs::remove_dir_all(&running.dir);
        }
    }

    /// Stop the compile, if one runs, and keep what it finished.
    pub(super) fn finish(&mut self, now: u64) {
        let Some(mut running) = self.running.take() else {
            return;
        };
        // A compile that reached its own deadline did not die; one gone before it did.
        let alive = running.ended.is_none() && running.load.alive() > 0;
        let ended = running.ended.or((!alive).then_some(now));
        let early_exit = ended
            .is_some_and(|ended| died(false, ended.saturating_sub(running.started), running.bound));
        // Dropped with its cgroup, so the count is final.
        drop(running.load.stop(now));
        let units = compile_load::finished_units(&running.dir);
        let mut progress = running.progress;
        let mut progress_valid = running.progress_valid;
        observe_progress(
            &mut progress,
            &mut progress_valid,
            ended.unwrap_or(now),
            units,
        );
        let _ = std::fs::remove_dir_all(&running.dir);
        self.push(
            running.study,
            AttemptWork {
                slot: running.slot,
                try_number: running.try_number,
                treatment: running.treatment,
                units,
                seconds: now.saturating_sub(running.started),
                load_seconds: Some(ended.unwrap_or(now).saturating_sub(running.started)),
                early_exit,
                started_unix: Some(running.started),
                target: running.target,
                progress,
                progress_valid,
                refused: None,
            },
        );
    }

    fn push(&mut self, study: String, row: AttemptWork) {
        if self.study != study {
            self.study = study;
            self.rows.clear();
        }
        self.rows.push(row);
    }

    /// The named compile did not run beside this try: that is kept, not left out.
    fn refuse(
        &mut self,
        study: String,
        slot: u32,
        try_number: u32,
        treatment: Treatment,
        code: &str,
    ) {
        log::warn!("outside work refused: {code}");
        self.push(
            study,
            AttemptWork {
                slot,
                try_number,
                treatment,
                units: 0,
                seconds: 0,
                load_seconds: None,
                early_exit: false,
                started_unix: None,
                target: None,
                progress: Vec::new(),
                progress_valid: false,
                refused: Some(code.to_owned()),
            },
        );
    }
}

impl DriverStudyAttempts {
    /// Keep an action study's outside work running while its attempt runs.
    pub(in crate::autotune::research::driver_attempts) fn tick_outside_work(
        &mut self,
        study: &ChildStudy,
        now: u64,
        running: bool,
    ) {
        if !matches!(study.stage, Stage::Action(_)) {
            return;
        }
        let target = self
            .host
            .game_process()
            .map(|target| (target.pid.as_u32(), target.start_ticks));
        let current = (running
            && target.is_some()
            && !self.host.health_blocked()
            && !self.host.cpu_pressure_withheld())
        .then(|| {
            let slot = self.host.attempt_index()?;
            let active = self
                .running
                .as_ref()
                .and_then(|(_, driver)| driver.active_slot())
                .filter(|active| active.index == slot)
                .map(|active| u32::from(active.attempt));
            #[cfg(test)]
            let active = active.or_else(|| self.running.is_none().then_some(0));
            Some((slot, active?, self.host.attempt_treatment()?))
        })
        .flatten();
        let same = self.pressure.outside.running.as_ref().is_some_and(|run| {
            current.is_some_and(|(slot, attempt, _)| {
                run.slot == slot && run.try_number == attempt && run.study == study.study_sha256
            })
        });
        if same {
            if let Some(run) = self.pressure.outside.running.as_mut() {
                let units = compile_load::finished_units(&run.dir);
                let alive = run.ended.is_none() && run.load.alive() > 0;
                sample(
                    &mut run.progress,
                    &mut run.progress_valid,
                    &mut run.ended,
                    now.max(run.started),
                    units,
                    alive,
                );
            }
            return;
        }
        self.pressure.outside.finish(now);
        let Some((slot, try_number, treatment)) = current else {
            return;
        };
        // A try whose work already ended keeps that one row: it is not compiled again with a fresh time budget.
        let outside = &self.pressure.outside;
        if outside.study == study.study_sha256
            && outside
                .rows
                .iter()
                .any(|row| row.slot == slot && row.try_number == try_number)
        {
            return;
        }
        let (Some(compile), Some(dir)) = (self.parent.compile_case.clone(), self.work_path(study))
        else {
            return;
        };
        let dir = dir.join(DIR);
        if !compile.matches() || compile_load::scratch(&dir).is_err() {
            let sha = study.study_sha256.clone();
            self.pressure
                .outside
                .refuse(sha, slot, try_number, treatment, "CompilerOrScratch");
            return;
        }
        let seconds = u64::from(self.parent.max_attempt_seconds).clamp(1, COMPILE_MAX_SECONDS);
        #[cfg(test)]
        let started = match self.pressure.worker {
            Some(worker) => OwnedLoad::start_bounded(
                WORKERS,
                seconds,
                COMPILE_MAX_SECONDS,
                now,
                &move |_, _| worker(),
            ),
            None => OwnedLoad::start_compile(WORKERS, &compile.compiler, &dir, seconds, now),
        };
        #[cfg(not(test))]
        let started = OwnedLoad::start_compile(WORKERS, &compile.compiler, &dir, seconds, now);
        match started {
            Ok(load) => {
                self.pressure.outside.running = Some(Running {
                    study: study.study_sha256.clone(),
                    slot,
                    try_number,
                    treatment,
                    target,
                    started: now,
                    ended: None,
                    bound: seconds,
                    progress: vec![ProgressSample {
                        at_unix: now,
                        units: compile_load::finished_units(&dir),
                    }],
                    progress_valid: true,
                    load,
                    dir,
                });
            }
            Err(code) => {
                let _ = std::fs::remove_dir_all(&dir);
                let sha = study.study_sha256.clone();
                self.pressure
                    .outside
                    .refuse(sha, slot, try_number, treatment, code);
            }
        }
    }

    fn work_path(&self, study: &ChildStudy) -> Option<PathBuf> {
        use std::os::fd::AsRawFd;
        let dir = open_dir(&self.campaign, STUDIES_DIR)
            .and_then(|studies| open_dir(&studies, dir_name(study)))
            .ok()?;
        std::fs::read_link(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            dir.as_raw_fd()
        ))
        .ok()
    }

    /// The study's outside-work record, once.
    pub(in crate::autotune::research::driver_attempts) fn seal_outside_work(
        &self,
        study: &ChildStudy,
        study_dir: &File,
    ) -> anyhow::Result<()> {
        if !matches!(study.stage, Stage::Action(_)) || self.parent.compile_case.is_none() {
            return Ok(());
        }
        let run = &self.pressure.outside;
        // A named compile that left no row is recorded as that: an empty list.
        let rows: &[AttemptWork] = if run.study == study.study_sha256 {
            &run.rows
        } else {
            &[]
        };
        let studies = open_dir(&self.campaign, STUDIES_DIR)?;
        let bytes = serde_json::to_vec(rows)?;
        crate::autotune::research::campaign_budget::ensure_room(
            &studies,
            study_dir,
            &self.parent,
            &[(FILE.to_owned(), bytes.clone())],
        )?;
        write_once(study_dir, self.parent.uid, &bytes)
    }
}

/// A statement of a compile that carries no rates.
fn unrated(state: &str) -> serde_json::Value {
    serde_json::json!({
        "state": state,
        "units_per_second_off": null,
        "units_per_second_on": null,
        "rate_scope": "WholeLoad",
        "exposure_units_per_second_off": null,
        "exposure_units_per_second_on": null,
        "attempts": 0,
        "failed_tries": 0,
        "treated_attempts_without_exposure": 0,
        "exposure_overlap_seconds": 0,
        "load_seconds": 0,
        "attempt_seconds": 0,
        "early_exits": 0,
        "safety_threshold": COMPILE_THRESHOLD,
        "verdict": null,
    })
}

/// The record as the final report states it. Only a journalled successful try is eligible for a rate. Whether a compile
/// was asked for is read from the study's intent, never from what was or was not recorded.
pub(crate) fn described(dir: &File, uid: u32) -> serde_json::Value {
    let intent = read_private(dir, "intent.json", uid)
        .ok()
        .and_then(|bytes| {
            serde_json::from_slice::<crate::autotune::research::ResearchIntentV1>(&bytes).ok()
        });
    let Some(intent) = intent else {
        return unrated("Unknown");
    };
    if intent.compile_case.is_none() {
        return unrated("NotNamed");
    }
    stated(dir, uid, &intent)
}

fn stated(
    dir: &File,
    uid: u32,
    intent: &crate::autotune::research::ResearchIntentV1,
) -> serde_json::Value {
    use std::os::fd::AsFd;

    use crate::autotune::research::{
        driver::build_schedule,
        journal::{AttemptOutcome, ResearchJournal},
    };

    let bytes = match read_private(dir, FILE, uid) {
        Ok(bytes) => bytes,
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            return unrated("Missing");
        }
        Err(_) => return unrated("Corrupt"),
    };
    let Ok(rows) = serde_json::from_slice::<Vec<AttemptWork>>(&bytes) else {
        return unrated("Corrupt");
    };
    let records = build_schedule(intent).ok().and_then(|schedule| {
        let journal = crate::syscall::openat_dir_nofollow(dir.as_fd(), "journal").ok()?;
        ResearchJournal::open(journal, uid, schedule)
            .ok()?
            .verify()
            .ok()
    });
    let Some(records) = records else {
        return unrated("Unknown");
    };
    let completed = records
        .into_iter()
        .filter_map(|record| {
            matches!(record.outcome, AttemptOutcome::Completed { .. })
                .then_some((record.slot.index, u32::from(record.slot.attempt)))
        })
        .collect();
    let receipts: Vec<serde_json::Value> = read_private(dir, "action-receipts.json", uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let latency: Option<crate::autotune::research::action_latency::LatencyRecord> =
        read_private(dir, crate::autotune::research::action_latency::FILE, uid)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    describe_rows(&rows, &completed, &receipts, latency.as_ref())
}

fn describe_rows(
    rows: &[AttemptWork],
    completed: &std::collections::BTreeSet<(u32, u32)>,
    receipts: &[serde_json::Value],
    latency: Option<&crate::autotune::research::action_latency::LatencyRecord>,
) -> serde_json::Value {
    let identities: std::collections::BTreeSet<_> =
        rows.iter().map(|row| (row.slot, row.try_number)).collect();
    if identities.len() != rows.len() {
        return unrated("Corrupt");
    }
    let accepted: Vec<_> = rows
        .iter()
        .filter(|row| completed.contains(&(row.slot, row.try_number)))
        .collect();
    let overlap = |row: &AttemptWork| -> Option<u64> {
        let (pid, ticks) = row.target?;
        let (from, until) = receipts
            .iter()
            .find(|receipt| {
                receipt["pid"].as_u64() == Some(u64::from(pid))
                    && receipt["start_ticks"].as_u64() == Some(ticks)
            })
            .and_then(crate::autotune::research::action_epochs::treated_interval)?;
        let begun = row.started_unix?;
        let ended = begun.checked_add(row.load_seconds?)?;
        Some(ended.min(until).saturating_sub(begun.max(from)))
    };
    let unbound = accepted
        .iter()
        .filter(|row| {
            row.treatment == Treatment::On && overlap(row).is_none_or(|seconds| seconds == 0)
        })
        .count();
    let rate = |side: Treatment| {
        let mut units = 0u64;
        let mut seconds = 0u64;
        for row in accepted.iter().filter(|row| row.treatment == side) {
            units = units.checked_add(row.units)?;
            seconds = seconds.checked_add(row.load_seconds?)?;
        }
        (seconds > 0).then(|| units as f64 / seconds as f64)
    };
    let exposure_rate = |side: Treatment| -> Option<f64> {
        use crate::autotune::research::action_epochs::{pair_ranges, treated_interval};
        let latency = latency?;
        if latency.pairs.is_empty() {
            return None;
        }
        let mut total_units = 0u64;
        let mut total_seconds = 0u64;
        for pair in &latency.pairs {
            let on = accepted
                .iter()
                .find(|row| row.slot == pair.on_slot && row.treatment == Treatment::On)?;
            let off = accepted
                .iter()
                .find(|row| row.slot == pair.off_slot && row.treatment == Treatment::Off)?;
            let (pid, ticks) = on.target?;
            if pair.on_process.pid.as_u32() != pid
                || pair.on_process.start_ticks != ticks
                || off.target? != (pair.off_process.pid.as_u32(), pair.off_process.start_ticks)
            {
                return None;
            }
            let treated = receipts
                .iter()
                .find(|receipt| {
                    receipt["pid"].as_u64() == Some(u64::from(pid))
                        && receipt["start_ticks"].as_u64() == Some(ticks)
                })
                .and_then(treated_interval)?;
            let on_start = on.started_unix?;
            let off_start = off.started_unix?;
            let (on_range, off_range) = pair_ranges(treated, on_start, off_start);
            let range = match side {
                Treatment::On => on_range,
                Treatment::Off => off_range,
            };
            // Receipt seconds are truncated. Exclude both uncertain edges before using sample intervals.
            let uncertainty_seconds =
                crate::autotune::research::action_epochs::UNCERTAINTY_MS / 1_000;
            let from = range.0.checked_add(uncertainty_seconds)?;
            let until = range.1.checked_sub(uncertainty_seconds)?;
            let row = if side == Treatment::On { on } else { off };
            // Nothing is watched after the load ended.
            let loaded_until = row.started_unix?.checked_add(row.load_seconds?)?;
            let (units, seconds) = progress_inside(
                &row.progress,
                row.progress_valid,
                from,
                until.min(loaded_until),
            )?;
            if seconds < MIN_EXPOSURE_SECONDS {
                return None;
            }
            total_units = total_units.checked_add(units)?;
            total_seconds = total_seconds.checked_add(seconds)?;
        }
        (total_seconds > 0).then(|| total_units as f64 / total_seconds as f64)
    };
    let (held_off, held_on) = (exposure_rate(Treatment::Off), exposure_rate(Treatment::On));
    // Every journalled success was to have the compile beside it.
    let covered = !completed.is_empty() && completed.iter().all(|key| identities.contains(key));
    let refused = accepted.iter().any(|row| row.refused.is_some());
    let verdict = (unbound == 0 && covered && !refused)
        .then(|| compile_verdict(held_off, held_on))
        .flatten();
    // A compile that died beside the game is not one the game left to run: no rate of the rest says it was.
    let died_beside = rows.iter().any(|row| row.early_exit);
    let verdict = verdict.filter(|_| !died_beside);
    let state = match verdict {
        _ if died_beside => "Failed",
        Some(verdict) => verdict,
        None if refused => "Refused",
        None => "Incomplete",
    };
    serde_json::json!({
        "state": state,
        "units_per_second_off": rate(Treatment::Off),
        "units_per_second_on": rate(Treatment::On),
        "rate_scope": "WholeLoad",
        "exposure_units_per_second_off": held_off,
        "exposure_units_per_second_on": held_on,
        "attempts": accepted.len(),
        "failed_tries": rows.len() - accepted.len(),
        "treated_attempts_without_exposure": unbound,
        "exposure_overlap_seconds": accepted
            .iter()
            .filter(|row| row.treatment == Treatment::On)
            .filter_map(|row| overlap(row))
            .fold(0u64, u64::saturating_add),
        "load_seconds": rows.iter().filter_map(|row| row.load_seconds).fold(0u64, u64::saturating_add),
        "attempt_seconds": rows.iter().map(|row| row.seconds).fold(0u64, u64::saturating_add),
        "early_exits": rows.iter().filter(|row| row.early_exit).count(),
        "safety_threshold": COMPILE_THRESHOLD,
        "verdict": verdict,
    })
}

#[cfg(test)]
#[path = "driver_attempts_outside_tests.rs"]
mod tests;
