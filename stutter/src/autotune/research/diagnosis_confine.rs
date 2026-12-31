//! Confining the game to part of its physical cores for diagnosis case D2, which needs cores the game may not use
//! (PLAN 3). Only a campaign whose intent asks for it does this. No thread is ever written: the user manager is asked to
//! set `AllowedCPUs` on the game's own scope, which the kernel applies to every thread in it and takes back, with each
//! thread's own mask, when the property is cleared. The unit is named by its invocation, so a unit that has ended or
//! been replaced is never written. The record is durable before the request and stays until the settlement is proved.

use std::{
    collections::BTreeSet,
    fs::File,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use super::{
    action_child::ChildTarget,
    diagnosis_affinity::{ThreadAffinity, thread_replaced_or_gone, thread_start_ticks, threads_of},
    report_store::{read_private_bounded, write_new_bounded},
};

pub(crate) const RECORD_FILE: &str = "diagnosis-confinement.json";
const RECORD_SCHEMA: u32 = 1;
const MAX_RECORD: u64 = 1024 * 1024;
/// How many times a readback is taken before the kernel is judged not to have followed.
const READBACKS: u32 = 20;

#[path = "diagnosis_confine_bus.rs"]
pub(crate) mod bus;
#[cfg(test)]
#[path = "diagnosis_confine_fake_tests.rs"]
pub(crate) mod fake;

/// What the manager says of a unit now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UnitCpus {
    pub invocation: String,
    /// The CPUs the unit is restricted to; empty when it is not restricted.
    pub allowed: Vec<u32>,
    /// Whether the user manager has the cpuset controller, without which a restriction has no effect.
    pub cpuset: bool,
}

/// The three things D2 asks of the user manager.
pub(crate) trait UnitCpuPort: Send {
    /// The unit holding `pid`.
    fn unit_of(&mut self, pid: u32) -> anyhow::Result<String>;
    /// `None` when there is no such unit.
    fn read(&mut self, unit: &str) -> anyhow::Result<Option<UnitCpus>>;
    /// Restrict the unit, at runtime only; an empty list removes the restriction.
    fn write(&mut self, unit: &str, cpus: &[u32]) -> anyhow::Result<()>;
}

/// What a confinement is done through.
#[derive(Clone)]
pub(crate) struct ConfineHost {
    pub port: Arc<Mutex<Box<dyn UnitCpuPort>>>,
    pub proc_root: PathBuf,
    pub boot_id: String,
    pub uid: u32,
    pub app_id: u32,
    /// Between readbacks.
    pub pause: Duration,
}

impl ConfineHost {
    pub(crate) fn new(
        port: Box<dyn UnitCpuPort>,
        proc_root: &Path,
        boot_id: String,
        uid: u32,
        app_id: u32,
    ) -> Self {
        Self {
            port: Arc::new(Mutex::new(port)),
            proc_root: proc_root.to_owned(),
            boot_id,
            uid,
            app_id,
            pause: Duration::from_millis(50),
        }
    }

    fn read(&self, unit: &str) -> anyhow::Result<Option<UnitCpus>> {
        self.port
            .lock()
            .map_err(|_| anyhow::anyhow!("unit port poisoned"))?
            .read(unit)
    }

    fn write(&self, unit: &str, cpus: &[u32]) -> anyhow::Result<()> {
        self.port
            .lock()
            .map_err(|_| anyhow::anyhow!("unit port poisoned"))?
            .write(unit, cpus)
    }

    fn unit_of(&self, pid: u32) -> anyhow::Result<String> {
        self.port
            .lock()
            .map_err(|_| anyhow::anyhow!("unit port poisoned"))?
            .unit_of(pid)
    }

    fn still_the_game(&self, game: &ChildTarget) -> bool {
        let pid = game.pid.as_u32();
        thread_start_ticks(&self.proc_root, pid, pid) == Some(game.start_ticks)
    }

    /// Only the game's own Steam scope: a restriction on anything wider would confine processes that are not the game.
    fn game_scope(&self, unit: &str) -> bool {
        unit.len() <= 255
            && unit.starts_with(&format!("app-steam-app{}-", self.app_id))
            && unit.ends_with(".scope")
            && unit
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: u32,
    boot_id: String,
    study_sha256: String,
    attempt: u32,
    unit: String,
    invocation: String,
    applied: Vec<u32>,
    /// Every thread's mask before the request: never written back, only compared with.
    before: Vec<ThreadAffinity>,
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

/// How a record was settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Settled {
    /// There was no record.
    Nothing,
    /// The restriction is off and no recorded thread is still held by it.
    Restored,
    /// The unit, or the boot, that was restricted has ended.
    UnitGone,
}

fn within(cpus: &[u32], of: &[u32]) -> bool {
    cpus.iter().all(|cpu| of.contains(cpu))
}

/// The record in `dir`, `None` when there is none. Anything that cannot be read and understood is an error.
fn record(host: &ConfineHost, dir: &File) -> Result<Option<Record>, &'static str> {
    let bytes = match read_private_bounded(dir, RECORD_FILE, host.uid, MAX_RECORD) {
        Ok(bytes) => bytes,
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(_) => return Err("ConfinementRecordUnreadable"),
    };
    let record: Record = serde_json::from_slice(&bytes).map_err(|_| "ConfinementRecordCorrupt")?;
    if record.schema != RECORD_SCHEMA || record.applied.is_empty() {
        return Err("ConfinementRecordCorrupt");
    }
    Ok(Some(record))
}

/// Whether a recorded thread that is still alive is still held inside the restriction it did not choose.
fn still_held(host: &ConfineHost, record: &Record) -> bool {
    record.before.iter().any(|thread| {
        let (pid, tid) = (thread.pid.as_u32(), thread.tid.as_u32());
        if within(&thread.cpus, &record.applied)
            || thread_replaced_or_gone(&host.proc_root, pid, tid, thread.start_ticks)
        {
            return false;
        }
        let status = host
            .proc_root
            .join(pid.to_string())
            .join("task")
            .join(tid.to_string())
            .join("status");
        // An unreadable mask of a live thread proves nothing.
        std::fs::read_to_string(status)
            .ok()
            .and_then(|text| {
                let list = text
                    .lines()
                    .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?;
                crate::topology::parse_cpu_list(list.trim()).ok()
            })
            .is_none_or(|now| within(&now, &record.applied))
    })
}

fn unit_settlement(host: &ConfineHost, record: &Record) -> Result<Settled, &'static str> {
    if record.boot_id != host.boot_id {
        return Ok(Settled::UnitGone);
    }
    let same = |found: Option<UnitCpus>| found.filter(|unit| unit.invocation == record.invocation);
    let read = || {
        host.read(&record.unit)
            .map(same)
            .map_err(|_| "ConfinementUnitUnreadable")
    };
    let Some(unit) = read()? else {
        return Ok(Settled::UnitGone);
    };
    if !unit.allowed.is_empty() {
        // Someone else's restriction is theirs to keep.
        if unit.allowed != record.applied {
            return Err("ConfinementChangedElsewhere");
        }
        // Whether the request took effect is read back, so its own outcome is not needed.
        let _ = host.write(&record.unit, &[]);
    }
    for attempt in 0..READBACKS {
        if attempt > 0 {
            std::thread::sleep(host.pause);
        }
        match read()? {
            None => return Ok(Settled::UnitGone),
            Some(unit) if unit.allowed.is_empty() && !still_held(host, record) => {
                return Ok(Settled::Restored);
            }
            Some(_) => {}
        }
    }
    Err("ConfinementNotRestored")
}

/// Take the restriction off, if this record's unit still has it, and remove the record once that is proved. On every
/// error the record stays, and no further confinement is made while it does.
pub(crate) fn settle(host: &ConfineHost, dir: &File) -> Result<Settled, &'static str> {
    use std::os::fd::AsFd;
    let Some(record) = record(host, dir)? else {
        return Ok(Settled::Nothing);
    };
    let settled = unit_settlement(host, &record)?;
    crate::syscall::remove_file_at(dir.as_fd(), RECORD_FILE)
        .and_then(|()| dir.sync_all())
        .map_err(|_| "ConfinementRecordNotRemoved")?;
    Ok(settled)
}

/// Take off whatever restriction the campaign in `dir` still records, asking for a manager only when there is one.
/// A campaign does not finish while the game may still be confined.
pub(crate) fn settle_recorded(
    dir: &File,
    connect: impl FnOnce(&crate::autotune::research::ResearchIntentV1) -> anyhow::Result<ConfineHost>,
) -> Result<(), &'static str> {
    use std::os::fd::AsFd;
    match crate::syscall::openat_nofollow(dir.as_fd(), RECORD_FILE) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("ConfinementRecordUnreadable"),
        Ok(_) => {}
    }
    // A restriction does not outlive its boot, and no manager of an earlier boot can be asked about it.
    let earlier_boot =
        read_private_bounded(dir, RECORD_FILE, crate::syscall::geteuid(), MAX_RECORD)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok())
            .filter(|record| record.schema == RECORD_SCHEMA)
            .zip(crate::telemetry::identity::read_boot_id().ok())
            .is_some_and(|(record, boot)| record.boot_id != boot);
    if earlier_boot {
        return crate::syscall::remove_file_at(dir.as_fd(), RECORD_FILE)
            .and_then(|()| dir.sync_all())
            .map_err(|_| "ConfinementRecordNotRemoved");
    }
    let intent: crate::autotune::research::ResearchIntentV1 =
        read_private_bounded(dir, "intent.json", crate::syscall::geteuid(), MAX_RECORD)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or("ConfinementIntentUnreadable")?;
    let host = connect(&intent).map_err(|_| "ConfinementManagerUnreachable")?;
    settle(&host, dir).map(|_| ())
}

/// One game confined; dropping it takes the restriction off.
pub(crate) struct Confinement {
    host: ConfineHost,
    dir: File,
}

impl Confinement {
    /// Restrict the game's scope to `cpus`. Refused unless the game is the process named, its scope is its own and
    /// unrestricted, the user manager can restrict CPUs and no earlier record is outstanding.
    pub(crate) fn apply(
        host: &ConfineHost,
        dir: &File,
        study_sha256: &str,
        attempt: u32,
        game: &ChildTarget,
        cpus: &[u32],
    ) -> Result<Self, &'static str> {
        if record(host, dir)?.is_some() {
            return Err("ConfinementUnsettled");
        }
        let mut cpus = cpus.to_vec();
        cpus.sort_unstable();
        cpus.dedup();
        if cpus.is_empty() {
            return Err("ConfinementNoCpus");
        }
        let pid = game.pid.as_u32();
        if game.uid != host.uid || !host.still_the_game(game) {
            return Err("ConfinementGameChanged");
        }
        let unit = host.unit_of(pid).map_err(|_| "ConfinementUnitUnknown")?;
        if !host.game_scope(&unit) {
            return Err("ConfinementNotTheGamesScope");
        }
        let found = host
            .read(&unit)
            .map_err(|_| "ConfinementUnitUnreadable")?
            .ok_or("ConfinementUnitUnknown")?;
        if !found.cpuset {
            return Err("ConfinementCpusetNotDelegated");
        }
        if !found.allowed.is_empty() {
            return Err("ConfinementAlreadyRestricted");
        }
        let before = threads_of(&host.proc_root, pid).ok_or("ConfinementTreeUnknown")?;
        // The unit was asked for by process id: it is the game's only if the id still names the game.
        if !host.still_the_game(game) {
            return Err("ConfinementGameChanged");
        }
        let record = Record {
            schema: RECORD_SCHEMA,
            boot_id: host.boot_id.clone(),
            study_sha256: study_sha256.to_owned(),
            attempt,
            unit: unit.clone(),
            invocation: found.invocation.clone(),
            applied: cpus.clone(),
            before,
        };
        let bytes = serde_json::to_vec(&record).map_err(|_| "ConfinementNotRecorded")?;
        let held = Self {
            host: host.clone(),
            dir: dir.try_clone().map_err(|_| "ConfinementNotRecorded")?,
        };
        write_new_bounded(dir, RECORD_FILE, &bytes, MAX_RECORD)
            .map_err(|_| "ConfinementNotRecorded")?;
        // From here every refusal drops `held`, which settles the record.
        host.write(&unit, &cpus).map_err(|_| "ConfinementRefused")?;
        for readback in 0..READBACKS {
            if readback > 0 {
                std::thread::sleep(host.pause);
            }
            let set = host
                .read(&unit)
                .ok()
                .flatten()
                .is_some_and(|now| now.invocation == record.invocation && now.allowed == cpus);
            // Every thread of the game's tree, inside the unit or not, must have followed.
            let followed = threads_of(&host.proc_root, pid)
                .is_some_and(|threads| threads.iter().all(|thread| within(&thread.cpus, &cpus)));
            if set && followed && host.still_the_game(game) {
                return Ok(held);
            }
        }
        Err("ConfinementNotApplied")
    }
}

impl Drop for Confinement {
    fn drop(&mut self) {
        if let Err(code) = settle(&self.host, &self.dir) {
            log::warn!("the game's D2 restriction is not settled ({code}); its record is kept");
        }
    }
}

#[cfg(test)]
#[path = "diagnosis_confine_tests.rs"]
mod tests;
