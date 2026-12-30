//! The diagnosis cases inside the funnel. While a case's attempt runs, the campaign runs the case's own bounded load (if
//! it has one) and reads it; when the study is sealed, the case record is derived from the attempt's archived window.
//! Anything that ends the attempt or a health stop ends the load.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use crate::autotune::research::{
    child_study::{ChildStudy, Stage},
    child_verify_rules::processes_of,
    diagnosis_confine::{self, Confinement},
    driver_attempts::{DriverStudyAttempts, STUDIES_DIR, dir_name, open_dir},
    oracle_cases::{
        diagnosis_campaign,
        diagnosis_case::{CaseSetup, CaseTopology, D2ExposureSample, DiagnosisCase, compile_load},
    },
    pressure_control::owned_load::{MAX_SECONDS, MAX_WORKERS, OwnedLoad, placement},
    report::AttemptEvidenceV1,
};

const IO_FILE: &str = "diagnosis-io.bin";
const COMPILE_DIR: &str = "diagnosis-compile";

#[derive(Default)]
pub(super) struct DiagnosisRun {
    /// The study and attempt the running setup belongs to.
    owner: Option<(String, u32)>,
    /// The study and attempt whose setup has ended, however it ended: it is not set up again.
    ended: Option<(String, u32)>,
    load: Option<OwnedLoad>,
    game_cpus: String,
    game_pid: Option<u32>,
    case: Option<DiagnosisCase>,
    d2_exposure: Vec<D2ExposureSample>,
    d2_observations_complete: bool,
    io_file: Option<PathBuf>,
    compile_dir: Option<PathBuf>,
    shared_device: Option<bool>,
    blocked: Option<String>,
    topology: Option<CaseTopology>,
    /// The game confined for D2, given back when the case ends or this run is dropped.
    confinement: Option<Confinement>,
    /// The CPUs the game had before D2 confined it.
    confined_from: Option<String>,
    /// Whether this process has already looked for a record a killed driver left.
    looked_for_confinement: bool,
    /// Stands in for the game's process tree, where there is no game process.
    #[cfg(test)]
    scripted_tree: Option<(Vec<u32>, String)>,
    origin: Option<std::time::Instant>,
    /// The finished setup of a study.
    finished: Option<(String, CaseSetup)>,
}

impl DiagnosisRun {
    /// As a killed driver leaves it: the game still confined, only the record left, and a driver that has not looked.
    #[cfg(test)]
    pub(super) fn abandon_confinement(&mut self) -> bool {
        self.looked_for_confinement = false;
        self.confinement.take().map(std::mem::forget).is_some()
    }

    #[cfg(test)]
    pub(super) fn loading(&self) -> bool {
        self.load.is_some()
    }

    #[cfg(test)]
    pub(super) fn finished_units(&self) -> Option<u64> {
        self.finished.as_ref()?.1.compile_units
    }

    fn milliseconds(&self) -> u64 {
        self.origin.map_or(0, |origin| {
            u64::try_from(origin.elapsed().as_millis()).unwrap_or(u64::MAX)
        })
    }

    /// Stop the load (if any), keep the finished setup and remove the file the writer left.
    fn finish(&mut self, now: u64) {
        self.sample_d2(now);
        let Some((study, attempt)) = self.owner.take() else {
            return;
        };
        self.ended = Some((study.clone(), attempt));
        let monotonic = self.milliseconds();
        let load = self.load.take().map(|mut load| {
            load.sample(now, monotonic);
            load.stop(now)
        });
        if let Some(file) = self.io_file.take() {
            let _ = std::fs::remove_file(file);
        }
        // The load is stopped (its cgroup killed with it), so the counts are final.
        let compile_units = self.compile_dir.take().map(|dir| {
            let units = compile_load::finished_units(&dir);
            let _ = std::fs::remove_dir_all(dir);
            units
        });
        // Only after the load is gone, so the game never shares its narrow cores with it.
        self.confinement = None;
        self.finished = Some((
            study,
            CaseSetup {
                attempt,
                confined_from: self.confined_from.take(),
                game_cpus: std::mem::take(&mut self.game_cpus),
                d2_exposure: std::mem::take(&mut self.d2_exposure),
                d2_observations_complete: self.d2_observations_complete,
                load,
                compile_units,
                shared_device: self.shared_device.take(),
                blocked: self.blocked.take(),
                topology: self.topology.take(),
            },
        ));
        self.game_pid = None;
        self.case = None;
        self.d2_observations_complete = false;
    }

    fn sample_d2(&mut self, now: u64) {
        if self.case != Some(DiagnosisCase::Separated) {
            return;
        }
        let Some(game) = self.game_pid else { return };
        let observed = crate::autotune::research::diagnosis_affinity::tree_affinity_generation(
            std::path::Path::new("/proc"),
            game,
        );
        #[cfg(test)]
        let observed = self.scripted_tree.clone().or(observed);
        let Some((cpus, tree_generation)) = observed else {
            self.d2_observations_complete = false;
            return;
        };
        let topology = topology_snapshot();
        if crate::topology::parse_cpu_list(&topology.online).is_err()
            || topology.cores.len() != online_cpus().len()
            || topology.cores.iter().any(|core| {
                !matches!(crate::topology::parse_cpu_list(core), Ok(cpus) if !cpus.is_empty())
            })
        {
            self.d2_observations_complete = false;
            return;
        }
        if self.d2_exposure.last().is_none_or(|last| last.unix < now) {
            self.d2_exposure.push(D2ExposureSample {
                unix: now,
                monotonic_ms: self.milliseconds(),
                game_cpus: cpu_list(&cpus),
                tree_generation,
                topology_generation: topology_generation(&topology),
            });
        }
    }
}

/// CPUs as a list the topology parser reads back.
fn cpu_list(cpus: &[u32]) -> String {
    cpus.iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn online_cpus() -> Vec<u32> {
    std::fs::read_to_string("/sys/devices/system/cpu/online")
        .ok()
        .and_then(|list| crate::topology::parse_cpu_list(list.trim()).ok())
        .unwrap_or_default()
}

fn topology_snapshot() -> CaseTopology {
    let online = online_cpus();
    CaseTopology {
        online: cpu_list(&online),
        cores: online
            .iter()
            .map(|cpu| cpu_list(&super::smt_siblings(*cpu)))
            .collect(),
    }
}

fn topology_generation(topology: &CaseTopology) -> String {
    serde_json::to_vec(topology)
        .map(|bytes| stutter_core::hash::sha256_hex(&bytes))
        .unwrap_or_default()
}

/// Whether the file's directory and the game's own working directory are on one filesystem device; `None` when either
/// cannot be read.
fn same_device(file: &std::path::Path, game: u32) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    let ours = std::fs::metadata(file.parent()?).ok()?.dev();
    let theirs = std::fs::metadata(format!("/proc/{game}/cwd")).ok()?.dev();
    Some(ours == theirs)
}

/// The CPUs a case's contenders are pinned to: the game's own for contention; for the separated control only CPUs of
/// physical cores none of whose threads the game may use (none when it leaves no such core). The game is never moved.
fn case_cpus(
    case: DiagnosisCase,
    game: &[u32],
    online: &[u32],
    siblings: &dyn Fn(u32) -> Vec<u32>,
) -> Vec<u32> {
    let candidates: Vec<u32> = match case {
        DiagnosisCase::Contention | DiagnosisCase::Compile => game.to_vec(),
        // A core whose siblings cannot be read is not known to be separate.
        DiagnosisCase::Separated => online
            .iter()
            .copied()
            .filter(|cpu| {
                let core = siblings(*cpu);
                !core.is_empty() && core.iter().all(|thread| !game.contains(thread))
            })
            .collect(),
        _ => Vec::new(),
    };
    placement(&candidates, siblings, online.len())
}

impl DriverStudyAttempts {
    /// Advance a diagnosis study at `now`; `running` is whether an attempt is running.
    pub(in crate::autotune::research::driver_attempts) fn tick_diagnosis(
        &mut self,
        study: &ChildStudy,
        now: u64,
        running: bool,
    ) {
        if !self.pressure.diagnosis.looked_for_confinement {
            self.pressure.diagnosis.looked_for_confinement = true;
            if let Some(record) = self.confinement_record()
                && !diagnosis_confine::restore(
                    Path::new("/proc"),
                    &record,
                    diagnosis_confine::set_cpus,
                )
            {
                log::warn!("a game confined by an earlier driver was not fully given back");
            }
        }
        let Stage::Diagnosis(case) = study.stage else {
            return;
        };
        // The truths are frozen before the first case's study can have shown anything.
        if let Err(error) = diagnosis_campaign::commit_truths(&self.campaign, &self.parent, now) {
            log::warn!("diagnosis truths not committed: {error:#}");
            return;
        }
        let treated = running
            && self.host.attempt_treatment() == Some(crate::autotune::research::Treatment::On);
        let game = treated.then(|| self.host.game_process()).flatten();
        let attempt = game.and_then(|_| self.host.attempt_index());
        let (Some(game), Some(attempt)) = (game, attempt) else {
            self.pressure.diagnosis.finish(now);
            return;
        };
        // A health stop, or a platform that withholds owned CPU pressure (A47-01), stops the load and starts no new one.
        if self.host.health_blocked() || self.host.cpu_pressure_withheld() {
            self.pressure.diagnosis.finish(now);
            return;
        }
        let owner = (study.study_sha256.clone(), attempt);
        if self.pressure.diagnosis.ended.as_ref() == Some(&owner) {
            return;
        }
        if self.pressure.diagnosis.owner.as_ref() != Some(&owner) {
            self.pressure.diagnosis.finish(now);
            self.start_case(study, case, game.pid.as_u32(), now);
            self.pressure.diagnosis.owner = Some(owner);
        }
        let monotonic = self.pressure.diagnosis.milliseconds();
        if let Some(load) = self.pressure.diagnosis.load.as_mut() {
            load.sample(now, monotonic);
        }
        self.pressure.diagnosis.sample_d2(now);
    }

    fn start_case(&mut self, study: &ChildStudy, case: DiagnosisCase, game: u32, now: u64) {
        // Every thread of the game and of its Wine and helper processes, not one status file: a load kept off only the main
        // thread's CPUs could land on a sibling of a thread the game moved elsewhere.
        let observed = crate::autotune::research::diagnosis_affinity::tree_affinity_generation(
            std::path::Path::new("/proc"),
            game,
        )
        .map(|(cpus, generation)| (cpu_list(&cpus), generation));
        #[cfg(test)]
        let observed = self
            .pressure
            .target_cpus
            .clone()
            .map(|cpus| {
                let generation = stutter_core::hash::sha256_hex(cpus.as_bytes());
                self.pressure.diagnosis.scripted_tree = crate::topology::parse_cpu_list(&cpus)
                    .ok()
                    .map(|list| (list, generation.clone()));
                (cpus, generation)
            })
            .or(observed);
        let Some((allowed, generation)) = observed else {
            log::info!(
                "diagnosis case {} cannot read the game's affinity",
                case.id()
            );
            return;
        };
        let (allowed, generation) = self
            .confine_for_separation(case, game, &allowed)
            .unwrap_or((allowed, generation));
        let seconds =
            u64::from(self.parent.max_owned_pressure_seconds_per_study).clamp(1, MAX_SECONDS);
        self.pressure.diagnosis.origin = Some(std::time::Instant::now());
        self.pressure.diagnosis.game_cpus = allowed.clone();
        self.pressure.diagnosis.case = Some(case);
        self.pressure.diagnosis.game_pid = Some(game);
        self.pressure.diagnosis.d2_exposure.clear();
        self.pressure.diagnosis.d2_observations_complete = false;
        if case == DiagnosisCase::Separated {
            let topology = topology_snapshot();
            self.pressure.diagnosis.topology = Some(topology.clone());
            self.pressure.diagnosis.d2_observations_complete = !topology.online.is_empty()
                && topology.cores.len() == online_cpus().len()
                && topology.cores.iter().all(|core| {
                    crate::topology::parse_cpu_list(core).is_ok_and(|cpus| !cpus.is_empty())
                });
            self.pressure.diagnosis.d2_exposure.push(D2ExposureSample {
                unix: now,
                monotonic_ms: 0,
                game_cpus: allowed.clone(),
                tree_generation: generation,
                topology_generation: topology_generation(&topology),
            });
        }
        let load = match case {
            DiagnosisCase::CleanIdle | DiagnosisCase::GpuSaturated => return,
            DiagnosisCase::Contention | DiagnosisCase::Separated => {
                let game = crate::topology::parse_cpu_list(&allowed).unwrap_or_default();
                let cpus = case_cpus(case, &game, &online_cpus(), &super::smt_siblings);
                if cpus.is_empty() {
                    log::info!("diagnosis case {} has no CPU to load", case.id());
                    if case == DiagnosisCase::Separated && !game.is_empty() {
                        self.pressure.diagnosis.blocked = Some("BlockedNoSeparateCores".to_owned());
                        let online = online_cpus();
                        self.pressure.diagnosis.topology = Some(CaseTopology {
                            online: cpu_list(&online),
                            cores: online
                                .iter()
                                .map(|cpu| cpu_list(&super::smt_siblings(*cpu)))
                                .collect(),
                        });
                    }
                    return;
                }
                #[cfg(test)]
                let started = match self.pressure.worker {
                    Some(worker) => {
                        OwnedLoad::start_with(cpus.len(), seconds, now, &move |_, _| worker())
                    }
                    None => OwnedLoad::start(cpus.len(), seconds, now),
                };
                #[cfg(not(test))]
                let started = OwnedLoad::start(cpus.len(), seconds, now);
                started.and_then(|mut load| {
                    load.place(&allowed, &cpus)?;
                    Ok(load)
                })
            }
            DiagnosisCase::Compile => {
                let game = crate::topology::parse_cpu_list(&allowed).unwrap_or_default();
                let cpus = case_cpus(case, &game, &online_cpus(), &super::smt_siblings);
                let compile = self.parent.compile_case.clone();
                let (Some(compile), Some(dir)) = (compile, self.study_path(study)) else {
                    return;
                };
                let dir = dir.join(COMPILE_DIR);
                if cpus.is_empty() || !compile.matches() || compile_load::scratch(&dir).is_err() {
                    log::info!("diagnosis case {} cannot compile here", case.id());
                    return;
                }
                self.pressure.diagnosis.compile_dir = Some(dir.clone());
                #[cfg(test)]
                let started = match self.pressure.worker {
                    Some(worker) => {
                        OwnedLoad::start_with(cpus.len(), seconds, now, &move |_, _| worker())
                    }
                    None => {
                        OwnedLoad::start_compile(cpus.len(), &compile.compiler, &dir, seconds, now)
                    }
                };
                #[cfg(not(test))]
                let started =
                    OwnedLoad::start_compile(cpus.len(), &compile.compiler, &dir, seconds, now);
                started.and_then(|mut load| {
                    load.place(&allowed, &cpus)?;
                    Ok(load)
                })
            }
            DiagnosisCase::BlockIo => {
                let Some(file) = self.study_path(study).map(|dir| dir.join(IO_FILE)) else {
                    return;
                };
                self.pressure.diagnosis.io_file = Some(file.clone());
                self.pressure.diagnosis.shared_device = same_device(&file, game);
                #[cfg(test)]
                if let Some(shared) = self.pressure.game_shares_device {
                    self.pressure.diagnosis.shared_device = Some(shared);
                }
                #[cfg(test)]
                let started = match self.pressure.io_worker {
                    Some(worker) => {
                        let target = file.clone();
                        OwnedLoad::start_with(1, seconds, now, &move |_, _| worker(&target))
                    }
                    None => OwnedLoad::start_io(&file, seconds, now),
                };
                #[cfg(not(test))]
                let started = OwnedLoad::start_io(&file, seconds, now);
                started
            }
        };
        match load {
            Ok(load) => self.pressure.diagnosis.load = Some(load),
            Err(code) => log::warn!("diagnosis case {} load refused: {code}", case.id()),
        }
    }

    fn confinement_record(&self) -> Option<PathBuf> {
        use std::os::fd::AsRawFd;
        std::fs::read_link(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            self.campaign.as_raw_fd()
        ))
        .ok()
        .map(|dir| dir.join(diagnosis_confine::RECORD_FILE))
    }

    /// Confine the game so that D2 has cores it may not use, where the campaign asks for that and there are none. The
    /// game's CPUs and tree identity as they are afterwards; `None` when nothing was moved.
    pub(super) fn confine_for_separation(
        &mut self,
        case: DiagnosisCase,
        game: u32,
        allowed: &str,
    ) -> Option<(String, String)> {
        if case != DiagnosisCase::Separated || !self.parent.d2_confine_game {
            return None;
        }
        let cpus = crate::topology::parse_cpu_list(allowed).ok()?;
        if !case_cpus(case, &cpus, &online_cpus(), &super::smt_siblings).is_empty() {
            return None;
        }
        let (kept, _) = diagnosis_confine::split(&cpus, &super::smt_siblings, MAX_WORKERS)?;
        let record = self.confinement_record()?;
        let proc_root = Path::new("/proc");
        let confinement = match Confinement::apply(
            proc_root,
            game,
            &kept,
            &record,
            diagnosis_confine::set_cpus,
        ) {
            Ok(confinement) => confinement,
            Err(code) => {
                log::warn!("the game was not confined for D2: {code}");
                return None;
            }
        };
        let (now, generation) =
            crate::autotune::research::diagnosis_affinity::tree_affinity_generation(
                proc_root, game,
            )?;
        self.pressure.diagnosis.confinement = Some(confinement);
        self.pressure.diagnosis.confined_from = Some(allowed.to_owned());
        self.pressure.diagnosis.game_cpus = cpu_list(&now);
        Some((cpu_list(&now), generation))
    }

    /// The study directory as another process can reach it: through this one's descriptor.
    fn study_path(&self, study: &ChildStudy) -> Option<PathBuf> {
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

    /// Seal a diagnosis study's case record, and the campaign's capture once every case has one. `true` when this
    /// study's attempt had its condition and gave a row.
    pub(in crate::autotune::research::driver_attempts) fn seal_diagnosis(
        &self,
        study: &ChildStudy,
        study_dir: &std::fs::File,
        evidence: &BTreeMap<u32, AttemptEvidenceV1>,
        now: u64,
    ) -> bool {
        let Stage::Diagnosis(case) = study.stage else {
            return false;
        };
        // The tick that saw the attempt end has already stopped its load and kept the setup.
        let sealed = || -> anyhow::Result<bool> {
            let setup = self
                .pressure
                .diagnosis
                .finished
                .as_ref()
                .filter(|(owner, _)| owner == &study.study_sha256)
                .map(|(_, setup)| setup.clone())
                .ok_or_else(|| anyhow::anyhow!("the case was never set up"))?;
            let mut processes = processes_of(evidence);
            let treated = processes
                .iter()
                .position(|process| process.slot == setup.attempt)
                .map(|index| processes.remove(index))
                .ok_or_else(|| anyhow::anyhow!("the treated attempt did not complete"))?;
            // A case study has one other attempt: the untreated one.
            let untreated = processes
                .pop()
                .ok_or_else(|| anyhow::anyhow!("the untreated attempt did not complete"))?;
            let held = diagnosis_campaign::seal(
                study_dir,
                self.parent.uid,
                case,
                setup,
                (&untreated, &treated),
            )?;
            let studies = open_dir(&self.campaign, STUDIES_DIR)?;
            diagnosis_campaign::capture_when_complete(
                &self.campaign,
                &studies,
                &self.parent,
                now.max(treated.completed_unix),
            )?;
            Ok(held)
        }();
        sealed
            .inspect_err(|error| log::warn!("diagnosis case not sealed: {error:#}"))
            .unwrap_or(false)
    }
}

#[cfg(test)]
#[path = "driver_attempts_diagnosis_tests.rs"]
mod tests;
