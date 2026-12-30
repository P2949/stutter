//! The bounded CPU load the owned-pressure control applies (PLAN G5). It is the campaign's own: separate worker
//! processes the campaign starts, bounded in number and time, each identified by pid and start time with the CPUs and
//! cgroup it ran in, and killed and reaped when the campaign stops (or drops) it. A worker also ends by itself at its
//! deadline, and as soon as the campaign process that started it is gone. It never touches another process, a device or
//! a file, and nothing here decides whether it should run.

use std::{
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use load_cgroup::LoadCgroup;
use serde::{Deserialize, Serialize};

/// The most worker processes a control may run: a load is meant to press the scheduler, never to starve the machine.
pub const MAX_WORKERS: usize = 4;
/// The longest a control's load may run before its workers stop themselves.
pub const MAX_SECONDS: u64 = 300;
/// The longest the one-worker compile runs: it has to be beside the whole of an attempt, the held stretch of a
/// session of twenty minutes included, or nothing was measured next to it.
pub const COMPILE_MAX_SECONDS: u64 = 1_800;

/// One worker process as the kernel showed it when it started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadProcess {
    pub pid: stutter_core::ids::Pid,
    pub start_ticks: u64,
    /// `Cpus_allowed_list`, the CPUs it could be placed on.
    pub cpus_allowed: String,
    /// Its unified-hierarchy cgroup.
    pub cgroup: String,
    /// The one CPU of the game's allowed set it was pinned to, when the load was placed.
    #[serde(default)]
    pub assigned_cpu: Option<u32>,
    /// CPU time it had consumed when it was stopped, in clock ticks.
    #[serde(default)]
    pub cpu_ticks: u64,
}

/// One worker as the kernel showed it at one moment of the load.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadReading {
    /// CPU time consumed so far, in clock ticks.
    pub cpu_ticks: u64,
    pub cpus_allowed: String,
    /// Bytes it has caused to be written to storage (`/proc/<pid>/io`), zero when that cannot be read.
    #[serde(default)]
    pub write_bytes: u64,
}

/// Every worker at one moment, by the wall clock and by the campaign's monotonic clock.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadSample {
    pub unix: u64,
    pub monotonic_ms: u64,
    /// In the order of `LoadRecord::processes`.
    pub workers: Vec<LoadReading>,
}

/// What a finished load says of itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadRecord {
    /// The campaign process that started the workers, and its start time.
    pub pid: stutter_core::ids::Pid,
    pub start_ticks: u64,
    pub uid: u32,
    pub workers: u32,
    pub processes: Vec<LoadProcess>,
    /// The CPUs the game was allowed to run on when the workers were placed on them (`Cpus_allowed_list`).
    #[serde(default)]
    pub target_cpus: String,
    /// The cgroup of the campaign process, under which the load's own cgroup was made.
    #[serde(default)]
    pub parent_cgroup: String,
    /// The kernel generation (device, inode) of the load's own cgroup directory when it was made, so a recorded path alone
    /// cannot stand for it; zero when none was recorded.
    #[serde(default)]
    pub cgroup_device: u64,
    #[serde(default)]
    pub cgroup_inode: u64,
    /// The kernel generation of the parent cgroup directory the load's own cgroup was made under, so the parent named by
    /// path is the directory it was made in; zero when none was recorded.
    #[serde(default)]
    pub parent_device: u64,
    #[serde(default)]
    pub parent_inode: u64,
    pub started_unix: u64,
    pub stopped_unix: u64,
    /// Every worker process was killed and reaped: the load is over, not merely asked to stop.
    pub all_joined: bool,
    /// The load's cgroup was then shown empty and removed: nothing it started, compilers included, is left running.
    #[serde(default)]
    pub cleaned: bool,
    /// Where the workers ran and what they had consumed, through the load: at most one reading per second.
    #[serde(default)]
    pub samples: Vec<LoadSample>,
}

/// A test fixture cgroup has no kernel directory; a live one always has a generation.
const FIXTURE_GENERATION: (u64, u64) = if cfg!(test) { (1, 1) } else { (0, 0) };
const FIXTURE_PARENT_GENERATION: (u64, u64) = if cfg!(test) { (2, 2) } else { (0, 0) };

/// A running load. Dropping it kills and reaps it.
pub struct OwnedLoad {
    children: Vec<Child>,
    record: LoadRecord,
    /// Removed when the load is, after its workers are reaped.
    cgroup: LoadCgroup,
}

/// The worker's own loop: spin until its deadline, or as soon as the process that started it is no longer its parent
/// (the campaign died). Returns the iterations done.
pub fn run_worker(seconds: u64, parent: u32) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(seconds.min(MAX_SECONDS));
    let mut spins = 0u64;
    while Instant::now() < deadline && std::os::unix::process::parent_id() == parent {
        for _ in 0..100_000 {
            spins = spins.wrapping_add(1);
            std::hint::black_box(spins);
        }
    }
    spins
}

fn field(pid: u32, file: &str, prefix: &str) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/{file}"))
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix(prefix).map(|v| v.trim().to_owned()))
        })
        .unwrap_or_default()
}

/// A process that does nothing until its deadline or until the process that started it is gone: something for a probe to
/// leave alone.
pub fn run_idle(seconds: u64, parent: u32) {
    let deadline = Instant::now() + Duration::from_secs(seconds.min(MAX_SECONDS * 24));
    while Instant::now() < deadline && std::os::unix::process::parent_id() == parent {
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The size of the file the I/O worker rewrites, and the most it writes in all.
const IO_FILE_BYTES: u64 = 64 * 1024 * 1024;
const IO_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// The I/O worker's loop: rewrite its own file in small durable writes until its deadline, its byte bound, or until the
/// process that started it is gone, then remove the file. It creates the file and never opens an existing one.
pub fn run_io_worker(seconds: u64, parent: u32, file: &Path) -> std::io::Result<u64> {
    use std::{
        io::{Seek, SeekFrom, Write},
        os::unix::fs::OpenOptionsExt,
    };
    let deadline = Instant::now() + Duration::from_secs(seconds.min(MAX_SECONDS));
    let mut target = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)?;
    let block = vec![0x5au8; 64 * 1024];
    let (mut written, mut offset) = (0u64, 0u64);
    while Instant::now() < deadline
        && written < IO_TOTAL_BYTES
        && std::os::unix::process::parent_id() == parent
    {
        if offset >= IO_FILE_BYTES {
            target.seek(SeekFrom::Start(0))?;
            offset = 0;
        }
        target.write_all(&block)?;
        target.sync_data()?;
        offset += block.len() as u64;
        written += block.len() as u64;
    }
    std::fs::remove_file(file)?;
    Ok(written)
}

/// User plus system time of a process and of the children it has reaped (a compile worker's compiles), in clock ticks
/// (the 14th to 17th fields of its `stat`).
fn cpu_ticks(pid: u32) -> u64 {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(11);
            let mut total = 0u64;
            for _ in 0..4 {
                total = total.saturating_add(fields.next()?.parse::<u64>().ok()?);
            }
            Some(total)
        })
        .unwrap_or(0)
}

/// Where to put a load that competes with a game allowed on `allowed`: one logical CPU of each physical core first, then
/// their siblings, at most `MAX_WORKERS`, and never as many as the machine has (one CPU is always left to the rest).
pub fn placement(
    allowed: &[u32],
    siblings: impl Fn(u32) -> Vec<u32>,
    machine_cpus: usize,
) -> Vec<u32> {
    let mut seen = std::collections::BTreeSet::new();
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    for &cpu in allowed {
        if seen.contains(&cpu) {
            rest.push(cpu);
        } else {
            first.push(cpu);
            seen.extend(siblings(cpu));
            seen.insert(cpu);
        }
    }
    first.extend(rest);
    first.truncate(MAX_WORKERS.min(machine_cpus.saturating_sub(1)));
    first
}

impl OwnedLoad {
    /// Start `workers` processes of this program's load-worker command. Refused when the load would be larger than the
    /// machine can spare (at most `MAX_WORKERS`, always leaving a CPU free) or longer than `MAX_SECONDS`.
    pub fn start(workers: usize, max_seconds: u64, now_unix: u64) -> Result<Self, &'static str> {
        let program = std::env::current_exe().map_err(|_| "OwnedLoadProgramUnknown")?;
        Self::start_with(workers, max_seconds, now_unix, &|seconds, parent| {
            let mut command = Command::new(&program);
            command
                .args(["research", "load-worker", "--seconds"])
                .arg(seconds.to_string())
                .arg("--parent")
                .arg(parent.to_string());
            command
        })
    }

    /// One worker of this program writing to `file`, which must not exist yet; the caller removes it after the stop.
    pub fn start_io(file: &Path, max_seconds: u64, now_unix: u64) -> Result<Self, &'static str> {
        let program = std::env::current_exe().map_err(|_| "OwnedLoadProgramUnknown")?;
        Self::start_with(1, max_seconds, now_unix, &|seconds, parent| {
            let mut command = Command::new(&program);
            command
                .args(["research", "load-worker", "--seconds"])
                .arg(seconds.to_string())
                .arg("--parent")
                .arg(parent.to_string())
                .arg("--io-file")
                .arg(file);
            command
        })
    }

    /// As `start`, with the caller's own worker command.
    pub fn start_with(
        workers: usize,
        max_seconds: u64,
        now_unix: u64,
        command: &dyn Fn(u64, u32) -> Command,
    ) -> Result<Self, &'static str> {
        Self::start_bounded(workers, max_seconds, MAX_SECONDS, now_unix, command)
    }

    pub(crate) fn start_bounded(
        workers: usize,
        max_seconds: u64,
        limit: u64,
        now_unix: u64,
        command: &dyn Fn(u64, u32) -> Command,
    ) -> Result<Self, &'static str> {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        if workers == 0 || workers > MAX_WORKERS || workers >= cpus {
            return Err("OwnedLoadSizeRefused");
        }
        if max_seconds == 0 || max_seconds > limit {
            return Err("OwnedLoadDurationRefused");
        }
        let pid = std::process::id();
        let start_ticks = crate::process_tree::process_starttime_at(Path::new("/proc"), pid)
            .ok_or("OwnedLoadIdentityUnknown")?;
        let cgroup = LoadCgroup::create()?;
        let parent_cgroup = cgroup.parent_shown();
        let (cgroup_device, cgroup_inode) =
            cgroup.identity().map_or(FIXTURE_GENERATION, |identity| {
                (identity.device, identity.inode)
            });
        let (parent_device, parent_inode) = cgroup
            .parent_identity()
            .unwrap_or(FIXTURE_PARENT_GENERATION);
        let mut load = Self {
            children: Vec::with_capacity(workers),
            cgroup,
            record: LoadRecord {
                pid: stutter_core::ids::Pid::new(pid),
                start_ticks,
                uid: crate::syscall::geteuid(),
                workers: u32::try_from(workers).map_err(|_| "OwnedLoadSizeRefused")?,
                processes: Vec::with_capacity(workers),
                target_cpus: String::new(),
                parent_cgroup,
                cgroup_device,
                cgroup_inode,
                parent_device,
                parent_inode,
                started_unix: now_unix,
                stopped_unix: 0,
                all_joined: false,
                cleaned: false,
                samples: Vec::new(),
            },
        };
        // Any failure drops `load`, which kills and reaps whatever had started.
        for _ in 0..workers {
            let mut worker = command(max_seconds, pid);
            crate::syscall::without_ambient_capabilities(&mut worker);
            load.cgroup.confine_before_exec(&mut worker)?;
            let child = worker
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| "OwnedLoadSpawnFailed")?;
            let id = child.id();
            load.children.push(child);
            let cgroup = load.cgroup.verify_member(id)?;
            let started = crate::process_tree::process_starttime_at(Path::new("/proc"), id)
                .ok_or("OwnedLoadIdentityUnknown")?;
            load.record.processes.push(LoadProcess {
                pid: stutter_core::ids::Pid::new(id),
                start_ticks: started,
                cpus_allowed: field(id, "status", "Cpus_allowed_list:"),
                cgroup,
                assigned_cpu: None,
                cpu_ticks: 0,
            });
        }
        Ok(load)
    }

    /// As `start`, each worker compiling in `scratch` with `compiler` instead of spinning.
    pub fn start_compile(
        workers: usize,
        compiler: &Path,
        scratch: &Path,
        max_seconds: u64,
        now_unix: u64,
    ) -> Result<Self, &'static str> {
        let program = std::env::current_exe().map_err(|_| "OwnedLoadProgramUnknown")?;
        let command = |seconds: u64, parent: u32| {
            let mut command = Command::new(&program);
            command
                .args(["research", "load-worker", "--seconds"])
                .arg(seconds.to_string())
                .arg("--parent")
                .arg(parent.to_string())
                .arg("--compile-with")
                .arg(compiler)
                .arg("--scratch")
                .arg(scratch);
            command
        };
        Self::start_bounded(
            workers,
            max_seconds,
            COMPILE_MAX_SECONDS,
            now_unix,
            &command,
        )
    }

    /// Pin each worker to its own CPU of `cpus`, which are CPUs the game itself may run on (`target`), so the load competes
    /// where the game runs. Only the load's own children are touched.
    pub fn place(&mut self, target: &str, cpus: &[u32]) -> Result<(), &'static str> {
        if cpus.len() != self.children.len() {
            return Err("OwnedLoadPlacementRefused");
        }
        for ((child, cpu), process) in self
            .children
            .iter()
            .zip(cpus)
            .zip(&mut self.record.processes)
        {
            let mask = crate::affinity::CpuMask::parse(&cpu.to_string())
                .map_err(|_| "OwnedLoadPlacementRefused")?;
            crate::affinity::set_affinity(stutter_core::ids::Tid::new(child.id()), &mask)
                .map_err(|_| "OwnedLoadPlacementRefused")?;
            process.assigned_cpu = Some(*cpu);
        }
        self.record.target_cpus = target.to_owned();
        Ok(())
    }

    /// Read every worker now. A second reading in the same second is not kept.
    pub fn sample(&mut self, unix: u64, monotonic_ms: u64) {
        if self
            .record
            .samples
            .last()
            .is_some_and(|last| last.unix >= unix)
            || self.record.samples.len() as u64 > MAX_SECONDS
        {
            return;
        }
        let workers = self
            .children
            .iter()
            .map(|child| LoadReading {
                cpu_ticks: cpu_ticks(child.id()),
                cpus_allowed: field(child.id(), "status", "Cpus_allowed_list:"),
                write_bytes: field(child.id(), "io", "write_bytes:").parse().unwrap_or(0),
            })
            .collect();
        self.record.samples.push(LoadSample {
            unix,
            monotonic_ms,
            workers,
        });
    }

    /// Stop the load, reap every worker, and say so.
    pub fn stop(mut self, now_unix: u64) -> LoadRecord {
        self.finish(now_unix);
        self.record.clone()
    }

    /// The workers started: pid and start time.
    pub fn workers(&self) -> Vec<(u32, u64)> {
        self.record
            .processes
            .iter()
            .map(|worker| (worker.pid.as_u32(), worker.start_ticks))
            .collect()
    }

    /// How many workers are still running.
    pub fn alive(&mut self) -> usize {
        self.children
            .iter_mut()
            .filter_map(|child| child.try_wait().ok())
            .filter(Option::is_none)
            .count()
    }

    fn finish(&mut self, now_unix: u64) {
        // Read while they still live: where each could run at the end and what it consumed. The last sample is that
        // reading when it was taken for this second.
        for (index, (child, process)) in self
            .children
            .iter()
            .zip(&mut self.record.processes)
            .enumerate()
        {
            let sampled = self
                .record
                .samples
                .last()
                .filter(|sample| sample.unix == now_unix)
                .and_then(|sample| sample.workers.get(index));
            process.cpus_allowed = sampled.map_or_else(
                || field(child.id(), "status", "Cpus_allowed_list:"),
                |reading| reading.cpus_allowed.clone(),
            );
            process.cpu_ticks =
                sampled.map_or_else(|| cpu_ticks(child.id()), |reading| reading.cpu_ticks);
        }
        let mut joined = true;
        for mut child in self.children.drain(..) {
            // A worker that already ended is reaped all the same.
            let _ = child.kill();
            joined &= child.wait().is_ok();
        }
        self.record.stopped_unix = now_unix.max(self.record.started_unix);
        self.record.all_joined = joined;
        self.record.cleaned = self.cgroup.settle();
    }
}

impl Drop for OwnedLoad {
    fn drop(&mut self) {
        if !self.children.is_empty() {
            self.finish(self.record.started_unix);
        }
    }
}

#[path = "load_cgroup.rs"]
pub(crate) mod load_cgroup;

#[cfg(test)]
#[path = "owned_load_tests.rs"]
mod tests;
