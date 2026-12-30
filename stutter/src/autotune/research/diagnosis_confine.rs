//! Confining the game to part of its physical cores for diagnosis case D2, which needs cores the game may not use
//! (PLAN 3). Only a campaign whose intent asks for it does this, and only where the game leaves no such core. The masks
//! the threads had are written down before the first one moves, and given back when the attempt ends, when this value
//! is dropped, and by the next driver that finds the record of one that was killed.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::diagnosis_affinity::{ThreadAffinity, thread_start_ticks, threads_of};

pub(crate) const RECORD_FILE: &str = "diagnosis-confinement.json";

/// Moves one thread; `false` when the kernel refused.
pub(crate) type SetCpus = fn(u32, &[u32]) -> bool;

pub(crate) fn set_cpus(tid: u32, cpus: &[u32]) -> bool {
    let list: Vec<String> = cpus.iter().map(u32::to_string).collect();
    crate::affinity::CpuMask::parse(&list.join(",")).is_ok_and(|mask| {
        crate::affinity::set_affinity(stutter_core::ids::Tid::new(tid), &mask).is_ok()
    })
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    game: u32,
    confined: Vec<u32>,
    threads: Vec<ThreadAffinity>,
}

/// The game's cores split in two: what the game keeps and, one list per core, what the competitors get. `None` with
/// fewer than two physical cores. The competitors get at most `most` cores and never more than half.
pub(crate) fn split(
    game: &[u32],
    siblings: &dyn Fn(u32) -> Vec<u32>,
    most: usize,
) -> Option<(Vec<u32>, Vec<u32>)> {
    let allowed: BTreeSet<u32> = game.iter().copied().collect();
    let mut cores: Vec<BTreeSet<u32>> = Vec::new();
    for &cpu in &allowed {
        if cores.iter().any(|core| core.contains(&cpu)) {
            continue;
        }
        let core = siblings(cpu);
        // A core whose siblings cannot be read cannot be shown to be separate.
        if !core.contains(&cpu) {
            return None;
        }
        cores.push(core.into_iter().collect());
    }
    let taken = (cores.len() / 2).min(most);
    if taken == 0 {
        return None;
    }
    let theirs: BTreeSet<u32> = cores
        .split_off(cores.len() - taken)
        .into_iter()
        .flatten()
        .collect();
    let kept: Vec<u32> = allowed
        .iter()
        .copied()
        .filter(|cpu| !theirs.contains(cpu))
        .collect();
    let competitors = allowed
        .into_iter()
        .filter(|cpu| theirs.contains(cpu))
        .collect();
    Some((kept, competitors))
}

/// One game confined; dropping it gives the masks back.
pub(crate) struct Confinement {
    record: PathBuf,
    proc_root: PathBuf,
    set: SetCpus,
}

impl ThreadAffinity {
    /// Whether this very thread is still alive; a reused id is another thread.
    fn still(&self, proc_root: &Path) -> bool {
        thread_start_ticks(proc_root, self.pid.as_u32(), self.tid.as_u32())
            == Some(self.start_ticks)
    }
}

impl Confinement {
    /// Confine every thread of the game's tree to `confined`. Nothing moves unless the record was written first, and a
    /// refusal gives back what had moved.
    pub(crate) fn apply(
        proc_root: &Path,
        game: u32,
        confined: &[u32],
        record: &Path,
        set: SetCpus,
    ) -> Result<Self, &'static str> {
        let threads = threads_of(proc_root, game).ok_or("ConfinementTreeUnknown")?;
        let written = Record {
            game,
            confined: confined.to_vec(),
            threads,
        };
        let bytes = serde_json::to_vec(&written).map_err(|_| "ConfinementNotRecorded")?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(record)
            .and_then(|mut file| {
                file.write_all(&bytes)?;
                file.sync_all()
            })
            .map_err(|_| "ConfinementNotRecorded")?;
        let confinement = Self {
            record: record.to_owned(),
            proc_root: proc_root.to_owned(),
            set,
        };
        for thread in &written.threads {
            // A thread pinned inside the kept CPUs stays where its owner put it.
            let own: Vec<u32> = thread
                .cpus
                .iter()
                .copied()
                .filter(|cpu| confined.contains(cpu))
                .collect();
            let to = if own.is_empty() { confined } else { &own };
            if thread.still(proc_root) && !set(thread.tid.as_u32(), to) && thread.still(proc_root) {
                return Err("ConfinementRefused");
            }
        }
        Ok(confinement)
    }
}

impl Drop for Confinement {
    fn drop(&mut self) {
        if !restore(&self.proc_root, &self.record, self.set) {
            log::warn!(
                "the game's CPU masks were not all given back; the record stays at {}",
                self.record.display()
            );
        }
    }
}

/// Give back what a record holds and remove it. `true` when there is nothing left to do.
pub(crate) fn restore(proc_root: &Path, record: &Path, set: SetCpus) -> bool {
    let bytes = match std::fs::read(record) {
        Ok(bytes) => bytes,
        Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
    };
    // A torn record was never followed by a move: it is written whole and synced before the first one.
    let Ok(written) = serde_json::from_slice::<Record>(&bytes) else {
        return std::fs::remove_file(record).is_ok();
    };
    let mut all = true;
    let mut known = BTreeMap::new();
    let mut union = BTreeSet::new();
    for thread in &written.threads {
        known.insert((thread.tid.as_u32(), thread.start_ticks), ());
        union.extend(thread.cpus.iter().copied());
        if thread.still(proc_root)
            && !set(thread.tid.as_u32(), &thread.cpus)
            && thread.still(proc_root)
        {
            all = false;
        }
    }
    // Threads started while the game was confined inherited the narrow mask.
    let union: Vec<u32> = union.into_iter().collect();
    for thread in threads_of(proc_root, written.game).unwrap_or_default() {
        if !known.contains_key(&(thread.tid.as_u32(), thread.start_ticks))
            && thread.cpus.iter().all(|cpu| written.confined.contains(cpu))
            && !set(thread.tid.as_u32(), &union)
            && thread.still(proc_root)
        {
            all = false;
        }
    }
    all && std::fs::remove_file(record).is_ok()
}

#[cfg(test)]
#[path = "diagnosis_confine_tests.rs"]
mod tests;
