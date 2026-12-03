//! Outside work measured beside an action experiment (PLAN G5's outside-work guardrail). When the intent names a
//! compiler, every attempt of an action study runs one unpinned fixed-work compile of the campaign's own, untreated and
//! treated alike, and keeps how many units it finished and for how long. No existing frozen policy says how much slower
//! such outside work may become under a game action, so the comparison is reported with that threshold unavailable and
//! never as a pass.

use std::{fs::File, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::autotune::research::{
    Treatment,
    child_study::{ChildStudy, Stage},
    driver_attempts::{DriverStudyAttempts, STUDIES_DIR, dir_name, open_dir},
    oracle_cases::diagnosis_case::compile_load,
    pressure_control::owned_load::{MAX_SECONDS, OwnedLoad},
    report_store::{read_private, write_new},
};

pub(crate) const FILE: &str = "outside-work.json";
const DIR: &str = "outside-compile";
/// One worker: enough to be real work, the least that disturbs what is being compared.
const WORKERS: usize = 1;

/// One attempt's outside work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AttemptWork {
    pub slot: u32,
    /// Which try of the slot this was (0 for the first): a failed try is kept, but only the last one of a slot is the try
    /// whose result the study used. Absent in a record made before it was kept, which is then its slot's only try.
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
}

struct Running {
    study: String,
    slot: u32,
    treatment: Treatment,
    target: Option<(u32, u64)>,
    started: u64,
    /// When the load was first seen to have ended, if it did before the attempt.
    ended: Option<u64>,
    load: OwnedLoad,
    dir: PathBuf,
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
        let Some(running) = self.running.take() else {
            return;
        };
        // Dropped with its cgroup, so the count is final.
        drop(running.load.stop(now));
        let units = compile_load::finished_units(&running.dir);
        let _ = std::fs::remove_dir_all(&running.dir);
        if self.study != running.study {
            self.study = running.study;
            self.rows.clear();
        }
        let try_number = self
            .rows
            .iter()
            .filter(|row| row.slot == running.slot)
            .count() as u32;
        self.rows.push(AttemptWork {
            slot: running.slot,
            try_number,
            treatment: running.treatment,
            units,
            seconds: now.saturating_sub(running.started),
            load_seconds: Some(running.ended.unwrap_or(now).saturating_sub(running.started)),
            early_exit: running.ended.is_some(),
            started_unix: Some(running.started),
            target: running.target,
        });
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
        let current = (running && target.is_some() && !self.host.health_blocked())
            .then(|| self.host.attempt_index().zip(self.host.attempt_treatment()))
            .flatten();
        let same = self.pressure.outside.running.as_ref().is_some_and(|run| {
            current.is_some_and(|(slot, _)| run.slot == slot && run.study == study.study_sha256)
        });
        if same {
            if let Some(run) = self.pressure.outside.running.as_mut()
                && run.ended.is_none()
                && run.load.alive() == 0
            {
                run.ended = Some(now.max(run.started));
            }
            return;
        }
        self.pressure.outside.finish(now);
        let Some((slot, treatment)) = current else {
            return;
        };
        let (Some(compile), Some(dir)) = (self.parent.compile_case.clone(), self.work_path(study))
        else {
            return;
        };
        let dir = dir.join(DIR);
        if !compile.matches() || compile_load::scratch(&dir).is_err() {
            log::info!("outside work cannot be compiled here");
            return;
        }
        let seconds = u64::from(self.parent.max_attempt_seconds).clamp(1, MAX_SECONDS);
        #[cfg(test)]
        let started = match self.pressure.worker {
            Some(worker) => OwnedLoad::start_with(WORKERS, seconds, now, &move |_, _| worker()),
            None => OwnedLoad::start_compile(WORKERS, &compile.compiler, &dir, seconds, now),
        };
        #[cfg(not(test))]
        let started = OwnedLoad::start_compile(WORKERS, &compile.compiler, &dir, seconds, now);
        match started {
            Ok(load) => {
                self.pressure.outside.running = Some(Running {
                    study: study.study_sha256.clone(),
                    slot,
                    treatment,
                    target,
                    started: now,
                    ended: None,
                    load,
                    dir,
                });
            }
            Err(code) => {
                let _ = std::fs::remove_dir_all(&dir);
                log::warn!("outside work refused: {code}");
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
        let run = &self.pressure.outside;
        if run.study != study.study_sha256 || run.rows.is_empty() {
            return Ok(());
        }
        match write_new(study_dir, FILE, &serde_json::to_vec(&run.rows)?) {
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
}

/// The record as the final report states it: each side's units per second, and that no threshold judges them.
pub(crate) fn described(dir: &File, uid: u32) -> Option<serde_json::Value> {
    let bytes = read_private(dir, FILE, uid).ok()?;
    let rows: Vec<AttemptWork> = serde_json::from_slice(&bytes).ok()?;
    // The try each slot's result stands on is its last; the earlier ones were failed or interrupted tries and are counted, not
    // rated, so their work is never mixed into the accepted attempt's rate.
    let accepted: Vec<&AttemptWork> = rows
        .iter()
        .filter(|row| {
            !rows
                .iter()
                .any(|other| other.slot == row.slot && other.try_number > row.try_number)
        })
        .collect();
    // Where the action was held, for the attempt's own game process, from the gate's receipts beside the record. A treated row
    // whose load did not live inside that exposure, or that names no receipt, is not a measure of the action and is not rated.
    let receipts: Vec<serde_json::Value> = read_private(dir, "action-receipts.json", uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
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
        if side == Treatment::On && unbound > 0 {
            return None;
        }
        // Over the time the load lived, not the attempt's: a load that finished early is not slow for the rest of it. A side
        // with a row that kept no lifespan states no rate.
        let mut units = 0u64;
        let mut seconds = 0u64;
        for row in accepted.iter().filter(|row| row.treatment == side) {
            units += row.units;
            seconds += row.load_seconds?;
        }
        (seconds > 0).then(|| units as f64 / seconds as f64)
    };
    Some(serde_json::json!({
        "units_per_second_off": rate(Treatment::Off),
        "units_per_second_on": rate(Treatment::On),
        "attempts": accepted.len(),
        "failed_tries": rows.len() - accepted.len(),
        "treated_attempts_without_exposure": unbound,
        "exposure_overlap_seconds": accepted
            .iter()
            .filter(|row| row.treatment == Treatment::On)
            .filter_map(|row| overlap(row))
            .sum::<u64>(),
        "load_seconds": rows.iter().filter_map(|row| row.load_seconds).sum::<u64>(),
        "attempt_seconds": rows.iter().map(|row| row.seconds).sum::<u64>(),
        "early_exits": rows.iter().filter(|row| row.early_exit).count(),
        "safety_threshold": "Unavailable",
        "verdict": null,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_gives_each_sides_rate_and_never_a_verdict() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let dir = File::open(root.path()).unwrap();
        let uid = crate::syscall::geteuid();
        assert_eq!(described(&dir, uid), None);
        let row = |slot, treatment, units| AttemptWork {
            slot,
            try_number: 0,
            treatment,
            units,
            seconds: 100,
            load_seconds: Some(100),
            early_exit: false,
            started_unix: None,
            target: None,
        };
        let rows = [row(0, Treatment::Off, 50), row(1, Treatment::On, 10)];
        write_new(&dir, FILE, &serde_json::to_vec(&rows).unwrap()).unwrap();
        let said = described(&dir, uid).unwrap();
        assert_eq!(said["units_per_second_off"], 0.5);
        assert!(
            said["units_per_second_on"].is_null(),
            "no receipt places the action over its load"
        );
        // A load that ended at 40 s of a 100 s attempt is rated over its 40 s, and the early exit is counted.
        let early = [AttemptWork {
            load_seconds: Some(40),
            early_exit: true,
            ..row(2, Treatment::Off, 20)
        }];
        std::fs::remove_file(root.path().join(FILE)).unwrap();
        write_new(&dir, FILE, &serde_json::to_vec(&early).unwrap()).unwrap();
        let said = described(&dir, uid).unwrap();
        assert_eq!(said["units_per_second_off"], 0.5);
        assert_eq!(
            (
                said["early_exits"].as_u64(),
                said["attempt_seconds"].as_u64()
            ),
            (Some(1), Some(100))
        );
        // A record from before the lifespan was kept states no rate.
        let old = r#"[{"slot":0,"treatment":"off","units":5,"seconds":10}]"#;
        std::fs::remove_file(root.path().join(FILE)).unwrap();
        write_new(&dir, FILE, old.as_bytes()).unwrap();
        assert!(described(&dir, uid).unwrap()["units_per_second_off"].is_null());
        std::fs::remove_file(root.path().join(FILE)).unwrap();
        write_new(&dir, FILE, &serde_json::to_vec(&rows).unwrap()).unwrap();
        assert_eq!(said["safety_threshold"], "Unavailable");
        assert!(said["verdict"].is_null());
    }
    #[test]
    fn a_failed_try_is_counted_but_never_rated_with_the_accepted_one() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let dir = File::open(root.path()).unwrap();
        let row = |try_number, units| AttemptWork {
            slot: 0,
            try_number,
            treatment: Treatment::Off,
            units,
            seconds: 100,
            load_seconds: Some(100),
            early_exit: false,
            started_unix: None,
            target: None,
        };
        write_new(
            &dir,
            FILE,
            &serde_json::to_vec(&[row(0, 900), row(1, 10)]).unwrap(),
        )
        .unwrap();
        let said = described(&dir, crate::syscall::geteuid()).unwrap();
        assert_eq!(said["units_per_second_off"], 0.1, "the accepted try alone");
        assert_eq!(
            (said["attempts"].as_u64(), said["failed_tries"].as_u64()),
            (Some(1), Some(1))
        );
    }
    #[test]
    fn a_treated_rate_stands_only_where_the_load_lived_inside_the_actions_exposure() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let dir = File::open(root.path()).unwrap();
        let uid = crate::syscall::geteuid();
        let on = |started| AttemptWork {
            slot: 1,
            try_number: 0,
            treatment: Treatment::On,
            units: 30,
            seconds: 100,
            load_seconds: Some(100),
            early_exit: false,
            started_unix: Some(started),
            target: Some((7, 70)),
        };
        let receipt = serde_json::json!([{"pid": 7, "start_ticks": 70, "applied_unix": 1_020, "settled_unix": 1_080,
            "measure_from_unix": 1_020, "measure_until_unix": 1_080}]);
        write_new(
            &dir,
            "action-receipts.json",
            &serde_json::to_vec(&receipt).unwrap(),
        )
        .unwrap();
        write_new(&dir, FILE, &serde_json::to_vec(&[on(1_000)]).unwrap()).unwrap();
        let said = described(&dir, uid).unwrap();
        assert_eq!(said["units_per_second_on"], 0.3);
        assert_eq!(said["exposure_overlap_seconds"], 60);
        // A load that ended before the action was applied measured nothing of it.
        std::fs::remove_file(root.path().join(FILE)).unwrap();
        let before = AttemptWork {
            load_seconds: Some(10),
            ..on(1_000)
        };
        write_new(&dir, FILE, &serde_json::to_vec(&[before]).unwrap()).unwrap();
        let said = described(&dir, uid).unwrap();
        assert!(said["units_per_second_on"].is_null());
        assert_eq!(said["treated_attempts_without_exposure"], 1);
        // Another game process's receipt is not this attempt's.
        std::fs::remove_file(root.path().join(FILE)).unwrap();
        let other = AttemptWork {
            target: Some((8, 80)),
            ..on(1_000)
        };
        write_new(&dir, FILE, &serde_json::to_vec(&[other]).unwrap()).unwrap();
        assert!(described(&dir, uid).unwrap()["units_per_second_on"].is_null());
    }
}
