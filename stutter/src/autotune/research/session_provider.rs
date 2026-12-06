//! The processes of an isolated session that the campaign itself runs: the compositor, the input helper, whatever the
//! operator's private session file names. The campaign does not choose them; it owns their lifetime. They are started
//! before the game is launched into the session, stopped only once the game is proven gone, and the input is refused
//! unless the helper it reaches is one of them. The controller unit's own cgroup kill covers the campaign dying.

use std::{
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use super::super::pressure_control::owned_load::load_cgroup::{
    CgroupIdentity, LoadCgroup, SettlePhase,
};
use crate::autotune::research::scripted_input::seat_socket_sink::trusted_helper;

/// The most processes one session names.
pub const MAX_PROCESSES: usize = 4;
/// How long a process has to create the path it is waited on for.
const READY_WITHIN: Duration = Duration::from_secs(10);

#[path = "session_provider_paths.rs"]
mod paths;
#[path = "session_readiness.rs"]
mod readiness;

#[path = "session_provider_record.rs"]
mod record;
use paths::{identity, process_definition_sha256, recover_ready_paths, remains};
use record::{RecoveryRecord, boot_id};

/// One process of the session: its executable and arguments, and the path whose appearance means it is ready.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct OwnedProcess {
    pub argv: Vec<String>,
    #[serde(default)]
    pub wait_for: Option<PathBuf>,
}

/// Who runs the session's processes. Tests supply their own.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptBinding {
    pub study_sha256: String,
    pub context_sha256: String,
    pub slot_index: u32,
    pub attempt: u8,
    pub work_unit_id: String,
    pub work_unit_definition_sha256: String,
    pub session_id: String,
}

pub trait SessionProvider: Send {
    fn bind_attempt(&mut self, _binding: AttemptBinding) -> Result<(), &'static str> {
        Ok(())
    }
    /// Bring the session up, if it is not already.
    fn start(&mut self) -> Result<(), &'static str>;
    /// Whether `pid` is a running process of the session this provider started.
    fn owns(&mut self, pid: u32) -> bool;
    /// Take the session down and say whether it is proven down: `Err` when a process group is not shown empty or a ready
    /// path is no longer the one this session made. A session not proven down is never reported as retired.
    fn stop(&mut self) -> Result<(), &'static str>;
    /// The attempt is over: take the session down and, only once that is proven and durably recorded, release the attempt it was
    /// bound to so the next slot or retry can bind. `stop` alone is also the cleanup before a fresh start, which must keep the
    /// binding, so the two are separate.
    fn retire(&mut self) -> Result<(), &'static str> {
        self.stop()
    }
}

/// The record's schema. Anything else, including a record from before this field existed, is ambiguous and refuses.
const RECORD_VERSION: u32 = 6;
/// The most a record may hold: it is read back whole, so it is bounded.
const MAX_RECORD_BYTES: u64 = 64 * 1024;

/// What the session owes, as it is written down: the leaders it has running now, so a crash after a start is still found,
/// and whatever an unsettled teardown left. Bound to this boot and user, so no identity from another is ever signalled.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Left {
    version: u32,
    boot_id: String,
    uid: u32,
    planned: bool,
    active: Vec<readiness::Identity>,
    escaped: Vec<readiness::Identity>,
    ready: Vec<(PathBuf, u64, u64)>,
    stuck_paths: Vec<PathBuf>,
    leftover: Vec<u32>,
    /// The exact owned helper file identities/content, arguments and ready paths; private argv and program bytes are not retained.
    process_definition_sha256: String,
    #[serde(default)]
    cgroup: Option<CgroupIdentity>,
    /// The exact generation of a load cgroup shown empty and removed, kept while any other obligation of the same teardown is
    /// outstanding, so a later start can tell a finished removal from a missing or replaced group.
    #[serde(default)]
    removed: Option<CgroupIdentity>,
    #[serde(default)]
    binding: Option<AttemptBinding>,
}

/// The session's processes as owned children.
pub struct CommandSession {
    processes: Vec<OwnedProcess>,
    process_definition_sha256: String,
    uid: u32,
    children: Vec<Child>,
    /// Process groups of earlier children that were not shown empty after they were stopped.
    leftover: Vec<u32>,
    /// Descendants that left their group and were still running after the teardown, by identity.
    escaped: Vec<readiness::Identity>,
    /// Ready paths a stop could not take down or found replaced, kept until they are gone: a later stop that finds nothing
    /// left to kill does not erase them.
    stuck_paths: Vec<PathBuf>,
    /// Where an unsettled obligation is written (private, beside the session file) so that a crash does not forget it: the next
    /// start reads it back, by identity, before anything is started.
    record: Option<RecoveryRecord>,
    /// Path to reconcile only when an admitted attempt asks to bring up the session.
    pending_record: Option<PathBuf>,
    /// A launch was recorded before spawn and has not completed readiness.
    planned: bool,
    /// The device and inode of each ready path as it was when this session saw it made ready, by process index, so a
    /// replacement of it is never removed as if it were ours.
    ready_ids: Vec<Option<(u64, u64)>>,
    ownership_unknown: bool,
    cgroup: Option<LoadCgroup>,
    binding: Option<AttemptBinding>,
    removed: Option<CgroupIdentity>,
    #[cfg(test)]
    test_cgroup_parent: Option<PathBuf>,
}

impl CommandSession {
    #[cfg(test)]
    pub(super) fn with_test_cgroup_parent(mut self, parent: PathBuf) -> Self {
        self.test_cgroup_parent = Some(parent);
        self
    }

    pub fn defer_record(mut self, path: PathBuf) -> Self {
        self.pending_record = Some(path);
        self
    }

    /// Keep unsettled obligations in `path`, and take back the ones an earlier run left there: a descendant still alive by the
    /// identity recorded, a ready path still in the way. A record that cannot be read is an obligation unknown, and refuses.
    #[cfg(test)]
    pub fn with_record(mut self, path: PathBuf) -> Result<Self, &'static str> {
        self.attach_record(path)?;
        Ok(self)
    }

    fn attach_record(&mut self, path: PathBuf) -> Result<(), &'static str> {
        const UNPROVEN: &str = "LongSessionTeardownUnproven";
        #[cfg(not(test))]
        if self.binding.is_none() {
            return Err(UNPROVEN);
        }
        let record = RecoveryRecord::open(&path, self.uid).map_err(|_| UNPROVEN)?;
        match super::super::report_store::read_private(&record.dir, &record.name, self.uid) {
            Ok(bytes) => {
                let left: Left = serde_json::from_slice(&bytes).map_err(|_| UNPROVEN)?;
                if left.version != RECORD_VERSION
                    || left.uid != self.uid
                    || self.process_definition_sha256 != left.process_definition_sha256
                {
                    return Err(UNPROVEN);
                }
                if left
                    .binding
                    .as_ref()
                    .is_some_and(|binding| self.binding.as_ref() != Some(binding))
                {
                    return Err(UNPROVEN);
                }
                #[cfg(not(test))]
                if left.binding.is_none() || self.binding.as_ref() != left.binding.as_ref() {
                    return Err(UNPROVEN);
                }
                let here = boot_id().ok_or(UNPROVEN)?;
                if left.boot_id != here {
                    return Err(UNPROVEN);
                }
                // A group already shown empty and removed is accepted only as that exact generation, gone from its own parent.
                let removed_before = match &left.removed {
                    Some(identity) => {
                        #[cfg(test)]
                        let found = match &self.test_cgroup_parent {
                            Some(parent) => LoadCgroup::recover_at(identity, parent),
                            None => LoadCgroup::recover(identity),
                        };
                        #[cfg(not(test))]
                        let found = LoadCgroup::recover(identity);
                        if !matches!(found, Ok(LoadCgroup::Removed)) {
                            return Err(UNPROVEN);
                        }
                        self.removed = left.removed.clone();
                        true
                    }
                    None => false,
                };
                let cgroup_settled = if let Some(identity) = &left.cgroup {
                    #[cfg(test)]
                    let mut group = match &self.test_cgroup_parent {
                        Some(parent) => LoadCgroup::recover_at(identity, parent),
                        None => LoadCgroup::recover(identity),
                    }
                    .map_err(|_| UNPROVEN)?;
                    #[cfg(not(test))]
                    let mut group = LoadCgroup::recover(identity).map_err(|_| UNPROVEN)?;
                    // The one durable sequence a live teardown uses, with the complete original obligations kept in every write:
                    // Requested before anything is killed, hierarchically Emptied before the group is removed, and nothing is
                    // cleared until the removal is shown. A write that fails stops before the next step.
                    let interim = |group: &LoadCgroup| -> Result<(), &'static str> {
                        let Some(identity) = group.identity() else {
                            return Ok(());
                        };
                        let bytes = serde_json::to_vec(&Left {
                            cgroup: Some(identity),
                            ..left.clone()
                        })
                        .map_err(|_| UNPROVEN)?;
                        record.write(&bytes).map_err(|_| UNPROVEN)
                    };
                    if !group.begin_settle() {
                        return Err(UNPROVEN);
                    }
                    interim(&group)?;
                    if !group.kill_until_empty() {
                        return Err(UNPROVEN);
                    }
                    interim(&group)?;
                    if !group.remove() {
                        return Err(UNPROVEN);
                    }
                    self.removed = group.identity().or_else(|| {
                        Some(CgroupIdentity {
                            phase: SettlePhase::Emptied,
                            ..identity.clone()
                        })
                    });
                    true
                } else if removed_before {
                    true
                } else if left.planned {
                    return Err(UNPROVEN);
                } else {
                    false
                };
                #[cfg(not(test))]
                if left.cgroup.is_none()
                    && left.removed.is_none()
                    && (!left.active.is_empty()
                        || !left.escaped.is_empty()
                        || !left.leftover.is_empty()
                        || !left.ready.is_empty()
                        || !left.stuck_paths.is_empty())
                {
                    return Err(UNPROVEN);
                }
                self.escaped = left
                    .active
                    .into_iter()
                    .chain(left.escaped)
                    .filter(|identity| readiness::alive(*identity))
                    .collect();
                self.leftover = left.leftover;
                self.stuck_paths = left
                    .stuck_paths
                    .into_iter()
                    .filter(|path| remains(path))
                    .collect();
                self.stuck_paths
                    .extend(recover_ready_paths(left.ready, cgroup_settled));
            }
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) => {}
            Err(_) => return Err(UNPROVEN),
        }
        self.record = Some(record);
        // What is still owed after the group is gone (or nothing, which takes the record away) is written before the session may be
        // used; a record that cannot be made durable keeps admission blocked.
        self.persist()
    }

    /// Write what is owed, durably and atomically, or take the record away once nothing is. A record that cannot be made
    /// durable is an error: nothing is then started on the strength of it.
    fn persist(&mut self) -> Result<(), &'static str> {
        const UNPROVEN: &str = "LongSessionTeardownUnproven";
        let Some(record) = &self.record else {
            #[cfg(test)]
            return Ok(());
            #[cfg(not(test))]
            return Err(UNPROVEN);
        };
        let active: Vec<readiness::Identity> = self
            .children
            .iter()
            .map(|child| readiness::identity_of(child.id()).ok_or(UNPROVEN))
            .collect::<Result<_, _>>()?;
        let planned = self.planned || self.ownership_unknown;
        if !planned
            && active.is_empty()
            && self.escaped.is_empty()
            && self.stuck_paths.is_empty()
            && self.leftover.is_empty()
            && self.cgroup.is_none()
        {
            self.removed = None;
            return record.clear().map_err(|_| UNPROVEN);
        }
        let left = Left {
            version: RECORD_VERSION,
            boot_id: boot_id().ok_or(UNPROVEN)?,
            uid: self.uid,
            planned,
            active,
            escaped: self.escaped.clone(),
            ready: self
                .processes
                .iter()
                .zip(&self.ready_ids)
                .filter_map(|(process, id)| {
                    let (device, inode) = (*id)?;
                    Some((process.wait_for.clone()?, device, inode))
                })
                .collect(),
            stuck_paths: self.stuck_paths.clone(),
            leftover: self.leftover.clone(),
            process_definition_sha256: self.process_definition_sha256.clone(),
            cgroup: self.cgroup.as_ref().and_then(LoadCgroup::identity),
            removed: self.removed.clone(),
            binding: self.binding.clone(),
        };
        let bytes = serde_json::to_vec(&left).map_err(|_| UNPROVEN)?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(UNPROVEN);
        }
        record.write(&bytes).map_err(|_| UNPROVEN)
    }

    /// `Err` for an empty or oversized list, a command without an absolute executable, or a path that is not absolute.
    pub fn new(processes: Vec<OwnedProcess>, uid: u32) -> Result<Self, &'static str> {
        let valid = |process: &OwnedProcess| {
            process
                .argv
                .first()
                .is_some_and(|program| std::path::Path::new(program).is_absolute())
                && process
                    .wait_for
                    .as_ref()
                    .is_none_or(|path| path.is_absolute())
        };
        if processes.is_empty() || processes.len() > MAX_PROCESSES || !processes.iter().all(valid) {
            return Err("LongSessionConfigInvalid");
        }
        let process_definition_sha256 =
            process_definition_sha256(&processes, uid).ok_or("LongSessionConfigInvalid")?;
        Ok(Self {
            processes,
            process_definition_sha256,
            uid,
            children: Vec::new(),
            leftover: Vec::new(),
            escaped: Vec::new(),
            stuck_paths: Vec::new(),
            record: None,
            pending_record: None,
            planned: false,
            ready_ids: Vec::new(),
            ownership_unknown: false,
            cgroup: None,
            removed: None,
            binding: None,
            #[cfg(test)]
            test_cgroup_parent: None,
        })
    }

    /// Settle the cgroup in the order the record can survive a crash at any point: requested, then killed and shown hierarchically
    /// empty and that written down, and only then removed. A record that cannot be written stops before the removal.
    fn settle_cgroup(&mut self) -> bool {
        if self
            .cgroup
            .as_ref()
            .and_then(LoadCgroup::identity)
            .is_none()
        {
            return self.cgroup.as_mut().is_none_or(LoadCgroup::settle);
        }
        let step = |session: &mut Self, run: fn(&mut LoadCgroup) -> bool| {
            session.cgroup.as_mut().is_none_or(run)
        };
        if !step(self, LoadCgroup::begin_settle) || self.persist().is_err() {
            return false;
        }
        if !step(self, LoadCgroup::kill_until_empty) || self.persist().is_err() {
            return false;
        }
        step(self, LoadCgroup::remove)
    }

    fn all_running(&mut self) -> bool {
        self.children.len() == self.processes.len()
            && self
                .children
                .iter_mut()
                .all(|child| matches!(child.try_wait(), Ok(None)))
    }

    fn bring_up(&mut self) -> Result<(), &'static str> {
        if process_definition_sha256(&self.processes, self.uid).as_deref()
            != Some(self.process_definition_sha256.as_str())
        {
            return Err("LongSessionTeardownUnproven");
        }
        for process in self.processes.clone() {
            const FAILED: &str = "LongSessionOwnedProcessDidNotStart";
            let program = PathBuf::from(process.argv.first().ok_or(FAILED)?);
            trusted_helper(&program, self.uid)?;
            // A ready path left from before would say nothing about this start.
            if process.wait_for.as_ref().is_some_and(|path| remains(path)) {
                return Err("LongSessionReadyPathAlreadyThere");
            }
            if self.cgroup.is_none() {
                #[cfg(test)]
                let group = match &self.test_cgroup_parent {
                    Some(parent) => LoadCgroup::under(parent)?,
                    None => LoadCgroup::create()?,
                };
                #[cfg(not(test))]
                let group = LoadCgroup::create()?;
                self.cgroup = Some(group.recorded());
                self.persist()?;
            }
            for group in &self.leftover {
                if !matches!(readiness::members(*group), Ok(members) if members.is_empty()) {
                    return Err("LongSessionTeardownUnproven");
                }
            }
            self.planned = true;
            self.persist()?;
            let mut command = Command::new(&program);
            self.cgroup
                .as_ref()
                .ok_or("LongSessionTeardownUnproven")?
                .confine_before_exec(&mut command)?;
            let child = crate::syscall::without_ambient_capabilities(&mut command)
                .args(&process.argv[1..])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .map_err(|_| FAILED)?;
            let group = child.id();
            self.cgroup
                .as_ref()
                .ok_or("LongSessionTeardownUnproven")?
                .verify_member(group)?;
            self.children.push(child);
            self.ready_ids.push(None);
            // Written down before anything else is waited for, so a crash from here on still finds it by identity.
            self.persist()?;
            let Some(ready) = &process.wait_for else {
                self.planned = false;
                self.persist()?;
                continue;
            };
            let began = Instant::now();
            // Ready only when this very process group made it so.
            while !readiness::ready(ready, group) {
                let alive = self
                    .children
                    .last_mut()
                    .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
                if !alive || began.elapsed() > READY_WITHIN {
                    return Err(FAILED);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            // Remembered, so that only this very file is removed at the end.
            if let Some(slot) = self.ready_ids.last_mut() {
                *slot = identity(ready);
            }
            self.planned = false;
            self.persist()?;
        }
        Ok(())
    }
}

impl SessionProvider for CommandSession {
    fn bind_attempt(&mut self, binding: AttemptBinding) -> Result<(), &'static str> {
        const FAILED: &str = "LongSessionTeardownUnproven";
        let valid_hash =
            |value: &str| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit());
        if !valid_hash(&binding.study_sha256)
            || !valid_hash(&binding.context_sha256)
            || !valid_hash(&binding.work_unit_definition_sha256)
            || binding.work_unit_id.is_empty()
            || binding.work_unit_id.len() > 128
            || binding.session_id.is_empty()
            || binding.session_id.len() > 128
        {
            return Err(FAILED);
        }
        if self
            .binding
            .as_ref()
            .is_some_and(|existing| existing != &binding)
        {
            return Err(FAILED);
        }
        self.binding = Some(binding);
        Ok(())
    }

    fn start(&mut self) -> Result<(), &'static str> {
        if let Some(path) = self.pending_record.take()
            && let Err(code) = self.attach_record(path.clone())
        {
            self.pending_record = Some(path);
            return Err(code);
        }
        self.persist()?;
        if self.all_running() {
            return Ok(());
        }
        // A session whose earlier teardown is not proven is not started over.
        self.stop()?;
        // Nor one whose obligations cannot be written down before anything is started.
        self.persist()?;
        self.bring_up().inspect_err(|_| {
            let _ = self.stop();
        })
    }

    fn retire(&mut self) -> Result<(), &'static str> {
        self.stop()?;
        // A binding is released only when nothing of the attempt remains and the empty state is durable; on any failure it is kept,
        // so an unproven or unwritten retirement still refuses the next slot.
        let kept = self.binding.take();
        if let Err(code) = self.persist() {
            self.binding = kept;
            return Err(code);
        }
        Ok(())
    }

    fn owns(&mut self, pid: u32) -> bool {
        self.children
            .iter_mut()
            .any(|child| child.id() == pid && matches!(child.try_wait(), Ok(None)))
    }

    /// Last started, first stopped. Each process leads its own group, so what it forked ends with it; it is reaped, and
    /// the ready path it made is removed.
    fn stop(&mut self) -> Result<(), &'static str> {
        let mut proven = if self.ownership_unknown {
            Err("LongSessionTeardownUnproven")
        } else {
            Ok(())
        };
        let kernel_contained = self
            .cgroup
            .as_ref()
            .is_some_and(|group| group.identity().is_some());
        while let Some(mut child) = self.children.pop() {
            // The tree as it is before its leader ends, so a descendant that left the group is still named.
            let tree = if matches!(child.try_wait(), Ok(None)) {
                // A snapshot supplements cgroup ownership by naming anything that escaped it; it never grants
                // authority to signal the numerical process group.
                match readiness::descendants(child.id()) {
                    Ok(tree) => tree,
                    Err(_) => {
                        proven = Err("LongSessionTeardownUnproven");
                        self.ownership_unknown = true;
                        Vec::new()
                    }
                }
            } else {
                // Readiness polling may already have reaped the leader. A numeric group
                // or parent match can then describe a different process.
                proven = Err("LongSessionTeardownUnproven");
                self.ownership_unknown = true;
                Vec::new()
            };
            // The retained Child handle names the direct child; the cgroup settles its complete descendant tree below.
            let _ = child.kill();
            let _ = child.wait();
            #[cfg(test)]
            if !kernel_contained {
                // Unit fixtures have no kernel cgroup. Settle only descendants captured by birth identity.
                for identity in &tree {
                    readiness::kill(*identity);
                }
                // Include a child that detached from the parent chain before the snapshot, still signaling only its
                // just-read process birth identity through pidfd.
                match readiness::members(child.id()) {
                    Ok(members) => {
                        for pid in members {
                            if let Some(identity) = readiness::identity_of(pid) {
                                readiness::kill(identity);
                            }
                        }
                    }
                    Err(_) => {
                        proven = Err("LongSessionTeardownUnproven");
                        self.ownership_unknown = true;
                    }
                }
            }
            // What it forked in its group was killed with it; show that nothing of the group still runs.
            if !kernel_contained {
                let began = Instant::now();
                loop {
                    match readiness::members(child.id()) {
                        Ok(members) if members.is_empty() => break,
                        Ok(_) if began.elapsed() < Duration::from_secs(5) => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Ok(_) | Err(_) => {
                            log::warn!("session process group {} was not shown empty", child.id());
                            self.leftover.push(child.id());
                            proven = Err("LongSessionTeardownUnproven");
                            break;
                        }
                    }
                }
            }
            // Defer this supplemental identity check until after the exact cgroup has settled.
            for identity in tree {
                if readiness::alive(identity) && !self.escaped.contains(&identity) {
                    self.escaped.push(identity);
                }
            }
            let index = self.children.len();
            let made = self.ready_ids.pop().flatten();
            if let Some(ready) = self
                .processes
                .get(index)
                .and_then(|process| process.wait_for.as_ref())
            {
                // Only the file this session saw made ready: a replacement is somebody else's and stays.
                match (identity(ready), made) {
                    (Some(now), Some(made)) if now == made => {
                        if std::fs::remove_file(ready).is_err() {
                            self.stuck_paths.push(ready.clone());
                            proven = Err("LongSessionReadyPathNotRemoved");
                        }
                    }
                    (Some(_), _) => {
                        self.stuck_paths.push(ready.clone());
                        proven = Err("LongSessionReadyPathReplaced");
                    }
                    (None, _) if remains(ready) => {
                        self.stuck_paths.push(ready.clone());
                        proven = Err("LongSessionTeardownUnproven");
                    }
                    (None, _) => {}
                }
            }
        }
        let group = self.cgroup.as_ref().and_then(LoadCgroup::identity);
        if self.settle_cgroup() {
            if group.is_some() {
                self.removed = group;
            }
            self.cgroup = None;
        } else {
            proven = Err("LongSessionTeardownUnproven");
        }
        // What an earlier stop could not settle is reconciled again now, from what is there, not from this call finding nothing
        // to stop: a group still running, a descendant still alive, a ready path still in the way is still unproven.
        let mut unsettled_groups = Vec::new();
        for group in self.leftover.drain(..) {
            match readiness::members(group) {
                Ok(members) if members.is_empty() => {}
                Ok(_) | Err(_) => {
                    unsettled_groups.push(group);
                    proven = Err("LongSessionTeardownUnproven");
                }
            }
        }
        self.leftover = unsettled_groups;
        for identity in &self.escaped {
            readiness::kill(*identity);
        }
        let began = Instant::now();
        while self
            .escaped
            .iter()
            .any(|identity| readiness::alive(*identity))
            && began.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.escaped.retain(|identity| readiness::alive(*identity));
        self.stuck_paths.retain(|path| remains(path));
        if proven.is_ok() && !(self.leftover.is_empty() && self.escaped.is_empty()) {
            proven = Err("LongSessionTeardownUnproven");
        }
        if proven.is_ok() && !self.stuck_paths.is_empty() {
            proven = Err("LongSessionReadyPathReplaced");
        }
        if proven.is_ok() {
            self.planned = false;
        }
        if self.persist().is_err() {
            proven = Err("LongSessionTeardownUnproven");
        }
        proven
    }
}

impl Drop for CommandSession {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
#[path = "session_provider_tests.rs"]
mod tests;
