//! Thermal context of an attempt: the CPU package and GPU edge temperatures read from the kernel's own
//! hwmon files when the attempt launched and when its result arrived. Two runs that start hot and cold,
//! or a run that ends near a throttle point, are not comparable measurements, so a study whose attempts
//! do not share a thermal context is not one comparison. Nothing here measures or controls anything: a
//! reading the host cannot take stays unknown, and an unknown is never read as cool.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Attempts of one study must start within this spread of each other (millidegrees C).
pub const MAX_START_SPREAD_MC: i32 = 10_000;
/// An attempt that ends within this margin of the sensor's own critical temperature (`temp1_crit`, read from the
/// hardware: 100 C for this CPU, 110 C for this GPU) is treated as thermally limited. Where a sensor reports
/// no limit, these fallbacks apply.
pub const LIMIT_MARGIN_MC: i32 = 5_000;
pub const CPU_CEILING_MC: i32 = 95_000;
pub const GPU_CEILING_MC: i32 = 100_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThermalReading {
    pub cpu_mc: Option<i32>,
    pub gpu_mc: Option<i32>,
    /// On the end reading only: the median GPU busy share over the benchmark's own window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_busy_percent: Option<u8>,
    /// On the end reading only: the GPU's median power draw over the same window, in milliwatts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_power_mw: Option<u32>,
    /// Which hwmon device and channel the CPU reading came from (a digest of driver name, device path and channel), so
    /// readings from different sensors are never read as one series. Absent from older records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_sensor: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_sensor: Option<u64>,
    /// A digest of the CPU frequency policy in force: driver, governor, energy preference, frequency limits and boost.
    /// Absent from older records and where the host has no cpufreq.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_policy: Option<u64>,
    /// The system's cumulative OOM kills (`/proc/vmstat`). Absent from older records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oom_kills: Option<u64>,
    /// A digest of which other tools tuned the machine: the sched_ext state and the known tuning daemons that ran.
    /// Absent from older records and where any of them could not be told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tuning_owners: Option<u64>,
    /// Busy and total CPU time of the whole host since boot (`/proc/stat`), so the load beside the game over an
    /// attempt is on record. It includes the game and is not judged: PLAN says outside use is recorded, not stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_busy_ticks: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_total_ticks: Option<u64>,
    /// CPU time the game process had used when the result arrived (on the end reading only): the host's busy time over
    /// the attempt less this is the load beside the game.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_cpu_ticks: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThermalContext {
    pub start: ThermalReading,
    pub end: ThermalReading,
    /// The sensors' own critical temperatures when the attempt launched (absent from older records).
    #[serde(default)]
    pub limit: ThermalReading,
}

fn temperature(dir: &Path, file: &str) -> Option<i32> {
    let value: i32 = std::fs::read_to_string(dir.join(file))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    // Millidegrees; anything outside a sane range is a bad reading, not a temperature.
    (0..=150_000).contains(&value).then_some(value)
}

/// Read the CPU package (`coretemp`/`k10temp`) and GPU (`amdgpu`) temperatures under a hwmon root.
pub fn read(hwmon_root: &Path) -> ThermalReading {
    let mut reading = read_file(hwmon_root, "temp1_input");
    // The hwmon root is `<sys>/class/hwmon`; the policy files are under the same `<sys>`.
    reading.cpu_policy = hwmon_root
        .parent()
        .and_then(Path::parent)
        .and_then(|sys| cpu_policy(&sys.join("devices/system/cpu")));
    // Only a `<root>/sys/class/hwmon` layout says where the host's `proc` is; anything else is not guessed at.
    let root = hwmon_root
        .ends_with("sys/class/hwmon")
        .then(|| hwmon_root.ancestors().nth(3))
        .flatten();
    reading.oom_kills = root.and_then(|root| oom_kills(&root.join("proc/vmstat")));
    reading.tuning_owners =
        root.and_then(|root| tuning_owners(&root.join("proc"), &root.join("sys"), hwmon_root));
    if let Some((busy, total)) = root.and_then(|root| cpu_ticks(&root.join("proc/stat"))) {
        (reading.cpu_busy_ticks, reading.cpu_total_ticks) = (Some(busy), Some(total));
    }
    reading
}

/// The GPU's power settings a tool can change while staying running: the power cap, the forced performance level and
/// the power profile. A file that is absent is recorded as absent; one that cannot be read leaves the state unknown.
fn gpu_power_settings(hwmon_root: &Path) -> Option<String> {
    let mut devices = Vec::new();
    for entry in std::fs::read_dir(hwmon_root).ok()? {
        let dir = entry.ok()?.path();
        if std::fs::read_to_string(dir.join("name")).is_ok_and(|name| name.trim() == "amdgpu") {
            devices.push(dir);
        }
    }
    devices.sort_unstable();
    let mut settings = String::new();
    for dir in devices {
        for file in [
            "power1_cap",
            "device/power_dpm_force_performance_level",
            "device/pp_power_profile_mode",
        ] {
            match std::fs::read_to_string(dir.join(file)) {
                Ok(text) => settings.push_str(text.trim()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                // A file that cannot be read is its own state: it must not blank the daemons and sched_ext with it.
                Err(_) => settings.push_str("unreadable"),
            }
            settings.push('\0');
        }
    }
    Some(settings)
}

fn tuning_owners(proc_root: &Path, sys_root: &Path, hwmon_root: &Path) -> Option<u64> {
    use crate::integrations::{Daemon, SchedExt};
    let report = crate::integrations::probe(proc_root, sys_root);
    if report.sched_ext == SchedExt::Unknown
        || report
            .daemons
            .values()
            .any(|state| *state == Daemon::Unknown)
    {
        return None;
    }
    let text = format!("{:?}{:?}", report.sched_ext, report.daemons);
    let gpu = gpu_power_settings(hwmon_root)?;
    Some(digest([text.as_str(), gpu.as_str()]))
}

/// CPU time the process has used, all its threads included, in the ticks of `/proc/stat`; `None` once it is gone or is
/// another process.
pub fn process_cpu_ticks(proc_root: &Path, pid: u32, start_ticks: u64) -> Option<u64> {
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    // The name may hold spaces and parentheses; the fields start after the last one.
    let fields = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .collect::<Vec<_>>();
    let number = |index: usize| fields.get(index)?.parse::<u64>().ok();
    (number(19)? == start_ticks).then_some(())?;
    number(11)?.checked_add(number(12)?)
}

/// The aggregate line of `stat`: busy time is everything but idle and I/O wait; guest time is already in user time.
fn cpu_ticks(stat: &Path) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string(stat).ok()?;
    let fields = text
        .lines()
        .next()?
        .strip_prefix("cpu ")?
        .split_whitespace()
        .take(8)
        .map(|field| field.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    if fields.len() < 8 {
        return None;
    }
    let total = fields
        .iter()
        .try_fold(0_u64, |sum, &v| sum.checked_add(v))?;
    Some((total - fields[3] - fields[4], total))
}

/// The same sensors' own critical temperatures.
pub fn read_limits(hwmon_root: &Path) -> ThermalReading {
    read_file(hwmon_root, "temp1_crit")
}

/// The `oom_kill` counter of a `vmstat` file.
fn oom_kills(vmstat: &Path) -> Option<u64> {
    std::fs::read_to_string(vmstat)
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("oom_kill "))?
        .trim()
        .parse()
        .ok()
}

/// FNV-1a over the parts, with a zero byte between them.
fn digest<'a>(parts: impl IntoIterator<Item = &'a str>) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let bytes = parts
        .into_iter()
        .enumerate()
        .flat_map(|(index, part)| (index > 0).then_some(0).into_iter().chain(part.bytes()));
    for byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// The frequency policy of every CPU under `cpu_root`, or `None` where there is no policy or a file that is present
/// cannot be read. Current frequencies are not part of it: they move with load.
fn cpu_policy(cpu_root: &Path) -> Option<u64> {
    let text = |path: &Path| match std::fs::read_to_string(path) {
        Ok(text) => Some(text.trim().to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(String::new()),
        Err(_) => None,
    };
    let mut policies = std::fs::read_dir(cpu_root.join("cpufreq"))
        .ok()?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    policies.retain(|name| name.starts_with("policy"));
    if policies.is_empty() {
        return None;
    }
    policies.sort_unstable();
    let mut parts = Vec::new();
    for policy in &policies {
        parts.push(policy.clone());
        for file in [
            "scaling_driver",
            "scaling_governor",
            "energy_performance_preference",
            "scaling_min_freq",
            "scaling_max_freq",
        ] {
            parts.push(text(&cpu_root.join("cpufreq").join(policy).join(file))?);
        }
    }
    for file in [
        "cpufreq/boost",
        "intel_pstate/no_turbo",
        "intel_pstate/min_perf_pct",
        "intel_pstate/max_perf_pct",
    ] {
        parts.push(text(&cpu_root.join(file))?);
    }
    Some(digest(parts.iter().map(String::as_str)))
}

/// A digest of the driver, the physical device and the channel a reading came from.
fn sensor_identity(dir: &Path, name: &str, file: &str) -> Option<u64> {
    // A sensor whose physical device cannot be resolved has no identity to freeze or compare.
    let device = std::fs::canonicalize(dir.join("device")).ok()?;
    let channel = file.split('_').next().unwrap_or(file);
    let label = std::fs::read_to_string(dir.join(format!("{channel}_label"))).unwrap_or_default();
    Some(digest([
        name,
        &device.to_string_lossy(),
        channel,
        label.trim(),
    ]))
}

/// One class's reading: with more than one matching device the sensor is ambiguous, so the reading is unknown rather
/// than whichever directory the filesystem listed first.
fn pick(found: &mut Vec<(i32, u64)>) -> (Option<i32>, Option<u64>) {
    found.sort_unstable_by_key(|(_, id)| *id);
    found.dedup_by_key(|(_, id)| *id);
    match found.as_slice() {
        [(value, id)] => (Some(*value), Some(*id)),
        _ => (None, None),
    }
}

fn read_file(hwmon_root: &Path, file: &str) -> ThermalReading {
    let mut reading = ThermalReading::default();
    let Ok(entries) = std::fs::read_dir(hwmon_root) else {
        return reading;
    };
    let (mut cpu, mut gpu) = (Vec::new(), Vec::new());
    let mut poisoned: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let Ok(name) = std::fs::read_to_string(dir.join("name")) else {
            continue;
        };
        let name = name.trim();
        let target = match name {
            "coretemp" | "k10temp" => &mut cpu,
            "amdgpu" => &mut gpu,
            _ => continue,
        };
        // A matching sensor that cannot be read, or whose device cannot be identified, makes its class unknown rather
        // than silently leaving another matching sensor to stand for it. Only the live reading is strict: a missing
        // critical-temperature file is the ordinary "no limit reported" case.
        let strict = file == "temp1_input";
        match (temperature(&dir, file), sensor_identity(&dir, name, file)) {
            (Some(value), Some(id)) => target.push((value, id)),
            _ if strict => poisoned.push(name.to_owned()),
            _ => {}
        }
    }
    (reading.cpu_mc, reading.cpu_sensor) = pick(&mut cpu);
    (reading.gpu_mc, reading.gpu_sensor) = pick(&mut gpu);
    if poisoned
        .iter()
        .any(|name| name == "coretemp" || name == "k10temp")
    {
        (reading.cpu_mc, reading.cpu_sensor) = (None, None);
    }
    if poisoned.iter().any(|name| name == "amdgpu") {
        (reading.gpu_mc, reading.gpu_sensor) = (None, None);
    }
    reading
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThermalState {
    /// No attempt recorded a thermal context (results from before it existed): nothing to hold them to.
    NotRecorded,
    Consistent,
    /// The attempts did not share a thermal context, or one ended thermally limited.
    Drifted,
    /// Some attempts recorded one and some did not, or a reading was missing.
    Unproven,
}

/// Whether every attempt recorded a context and they are one.
pub fn consistent(contexts: impl IntoIterator<Item = Option<ThermalContext>>) -> bool {
    state(&contexts.into_iter().collect::<Vec<_>>()) == ThermalState::Consistent
}

/// Judge a study's attempts together.
pub fn state(contexts: &[Option<ThermalContext>]) -> ThermalState {
    if contexts.iter().all(Option::is_none) {
        return ThermalState::NotRecorded;
    }
    let Some(all) = contexts.iter().copied().collect::<Option<Vec<_>>>() else {
        return ThermalState::Unproven;
    };
    let spread = |value: fn(&ThermalReading) -> Option<i32>| -> Option<(i32, i32)> {
        let temps: Option<Vec<i32>> = all.iter().map(|c| value(&c.start)).collect();
        let temps = temps?;
        Some((*temps.iter().min()?, *temps.iter().max()?))
    };
    // Readings from different devices or channels are not one series, whatever their values.
    let one_sensor = |id: fn(&ThermalReading) -> Option<u64>| {
        let mut seen = all
            .iter()
            .flat_map(|c| [id(&c.start), id(&c.end), id(&c.limit)])
            .flatten();
        seen.next()
            .is_none_or(|first| seen.all(|other| other == first))
    };
    let sensors_changed = !one_sensor(|r| r.cpu_sensor) || !one_sensor(|r| r.gpu_sensor);
    let ended_limited = all.iter().any(|c| {
        let ceiling =
            |limit: Option<i32>, fallback: i32| limit.map_or(fallback, |l| l - LIMIT_MARGIN_MC);
        c.end
            .cpu_mc
            .is_some_and(|t| t >= ceiling(c.limit.cpu_mc, CPU_CEILING_MC))
            || c.end
                .gpu_mc
                .is_some_and(|t| t >= ceiling(c.limit.gpu_mc, GPU_CEILING_MC))
    });
    let (cpu, gpu) = (spread(|r| r.cpu_mc), spread(|r| r.gpu_mc));
    // Every attempt launched under one CPU frequency policy and ended under one. The two may differ: a tool that
    // switches policy while a game runs does so in every attempt alike.
    // The same for which other tools were tuning the machine (PLAN P7: drift of owner state).
    let compare = |field: fn(&ThermalReading) -> Option<u64>| {
        let values = |end: bool| {
            all.iter()
                .map(move |c| field(if end { &c.end } else { &c.start }))
        };
        let changed = [false, true].into_iter().any(|end| {
            let mut known = values(end).flatten();
            known
                .next()
                .is_some_and(|first| known.any(|other| other != first))
        });
        let partly_unknown = [false, true]
            .into_iter()
            .any(|end| values(end).any(|v| v.is_some()) && values(end).any(|v| v.is_none()));
        (changed, partly_unknown)
    };
    let (policy_changed, policy_partly_unknown) = compare(|reading| reading.cpu_policy);
    let (owners_changed, owners_partly_unknown) = compare(|reading| reading.tuning_owners);
    // A process killed for memory while an attempt ran makes that attempt another condition. Swapping is not judged.
    let oom_killed = all
        .iter()
        .any(|c| matches!((c.start.oom_kills, c.end.oom_kills), (Some(a), Some(b)) if a != b));
    let oom_partly_unknown = all
        .iter()
        .flat_map(|c| [c.start.oom_kills, c.end.oom_kills])
        .fold((false, false), |(some, none), v| {
            (some || v.is_some(), none || v.is_none())
        })
        == (true, true);
    let drifted = ended_limited
        || sensors_changed
        || policy_changed
        || owners_changed
        || oom_killed
        || [cpu, gpu]
            .into_iter()
            .flatten()
            .any(|(low, high)| high - low > MAX_START_SPREAD_MC);
    if drifted {
        ThermalState::Drifted
    } else if cpu.is_none()
        || gpu.is_none()
        || policy_partly_unknown
        || owners_partly_unknown
        || oom_partly_unknown
        || all
            .iter()
            .any(|c| c.end.cpu_mc.is_none() || c.end.gpu_mc.is_none())
    {
        // A missing end temperature cannot show the attempt did not end limited or drifted.
        ThermalState::Unproven
    } else {
        ThermalState::Consistent
    }
}

/// The start temperatures a pilot ran in. Its confirmation must start within the same spread of them, so a host that
/// drifted between the two is not read as the same experiment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThermalBand {
    pub cpu_low_mc: i32,
    pub cpu_high_mc: i32,
    pub gpu_low_mc: i32,
    pub gpu_high_mc: i32,
    /// How far a confirmation's start may sit outside the pilot's own spread: twice what the pilot itself showed, within
    /// a floor and the hard ceiling, never a guessed constant. A band frozen before this field existed keeps the ceiling.
    #[serde(default = "default_tolerance_mc")]
    pub tolerance_mc: i32,
    /// The CPU and GPU sensors (device, channel) the pilot's starts were read from, so a confirmation read from a different
    /// sensor with a similar temperature is not read as the same experiment. Absent from a band frozen before they were bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_sensor: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_sensor: Option<u64>,
    /// The CPU frequency policy the pilot's attempts launched under. Absent from a band frozen before it was bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_policy: Option<u64>,
    /// The tools that tuned the machine while the pilot launched (`ThermalReading::tuning_owners`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tuning_owners: Option<u64>,
    /// The sensors' own critical temperatures the pilot ran under: a confirmation under a different limit is not the same
    /// experiment (A45-10). Absent from a band frozen before they were bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_limit_mc: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_limit_mc: Option<i32>,
}

fn default_tolerance_mc() -> i32 {
    MAX_START_SPREAD_MC
}

/// The least start-temperature tolerance, so a pilot that happened to start identically does not demand an exact match.
const MIN_START_TOLERANCE_MC: i32 = 2_000;

/// The band of a pilot's attempts; `None` unless every one recorded both start temperatures.
pub fn band(contexts: impl IntoIterator<Item = Option<ThermalContext>>) -> Option<ThermalBand> {
    let mut found: Option<ThermalBand> = None;
    let mut first = true;
    for context in contexts {
        let context = context?;
        let start = context.start;
        let limit = context.limit;
        let (cpu, gpu) = (start.cpu_mc?, start.gpu_mc?);
        let band = found.get_or_insert(ThermalBand {
            cpu_low_mc: cpu,
            cpu_high_mc: cpu,
            gpu_low_mc: gpu,
            gpu_high_mc: gpu,
            tolerance_mc: MAX_START_SPREAD_MC,
            cpu_sensor: start.cpu_sensor,
            gpu_sensor: start.gpu_sensor,
            cpu_policy: start.cpu_policy,
            tuning_owners: start.tuning_owners,
            cpu_limit_mc: limit.cpu_mc,
            gpu_limit_mc: limit.gpu_mc,
        });
        // Pilot attempts read from different sensors, or under different critical limits, are not one comparison: there is
        // no band, never one that quietly forgets which sensor or limit it was (A47-03, A48-04).
        if !first
            && (band.cpu_policy != start.cpu_policy || band.tuning_owners != start.tuning_owners)
        {
            return None;
        }
        if !first && (band.cpu_sensor != start.cpu_sensor || band.gpu_sensor != start.gpu_sensor) {
            return None;
        }
        if !first && (band.cpu_limit_mc != limit.cpu_mc || band.gpu_limit_mc != limit.gpu_mc) {
            return None;
        }
        first = false;
        band.cpu_low_mc = band.cpu_low_mc.min(cpu);
        band.cpu_high_mc = band.cpu_high_mc.max(cpu);
        band.gpu_low_mc = band.gpu_low_mc.min(gpu);
        band.gpu_high_mc = band.gpu_high_mc.max(gpu);
    }
    if let Some(band) = found.as_mut() {
        let observed = (band.cpu_high_mc - band.cpu_low_mc).max(band.gpu_high_mc - band.gpu_low_mc);
        band.tolerance_mc = observed
            .saturating_mul(2)
            .clamp(MIN_START_TOLERANCE_MC, MAX_START_SPREAD_MC);
    }
    found
}

impl ThermalBand {
    /// The band is ordered, plausible, and carries the tolerance its own spread derives, not an edited one.
    pub fn is_derived(&self) -> bool {
        self.is_ordered() && self.tolerance_mc == self.derived_tolerance_mc()
    }

    /// A band frozen before the tolerance was bound: ordered, with the ceiling it was given.
    pub fn is_legacy(&self) -> bool {
        self.is_ordered() && self.tolerance_mc == MAX_START_SPREAD_MC
    }

    fn is_ordered(&self) -> bool {
        const RANGE: std::ops::RangeInclusive<i32> = -50_000..=200_000;
        self.cpu_low_mc <= self.cpu_high_mc
            && self.gpu_low_mc <= self.gpu_high_mc
            && [
                self.cpu_low_mc,
                self.cpu_high_mc,
                self.gpu_low_mc,
                self.gpu_high_mc,
            ]
            .iter()
            .all(|value| RANGE.contains(value))
    }

    fn derived_tolerance_mc(&self) -> i32 {
        let observed = (self.cpu_high_mc - self.cpu_low_mc).max(self.gpu_high_mc - self.gpu_low_mc);
        observed
            .saturating_mul(2)
            .clamp(MIN_START_TOLERANCE_MC, MAX_START_SPREAD_MC)
    }

    /// Whether an attempt started within the spread of every pilot start.
    pub fn admits(&self, context: Option<ThermalContext>) -> bool {
        let inside = |value: Option<i32>, low: i32, high: i32| {
            value.is_some_and(|value| {
                value >= high.saturating_sub(self.tolerance_mc)
                    && value <= low.saturating_add(self.tolerance_mc)
            })
        };
        context.is_some_and(|context| {
            // A band that names its sensors admits only readings from those sensors; a band frozen before they were bound
            // (legacy) cannot say, and keeps its temperature-only meaning.
            let sensors = self
                .cpu_sensor
                .is_none_or(|id| context.start.cpu_sensor == Some(id))
                && self
                    .gpu_sensor
                    .is_none_or(|id| context.start.gpu_sensor == Some(id));
            // A band that names the sensors' limits admits only attempts that ran under those same limits.
            let limits = self
                .cpu_limit_mc
                .is_none_or(|limit| context.limit.cpu_mc == Some(limit))
                && self
                    .gpu_limit_mc
                    .is_none_or(|limit| context.limit.gpu_mc == Some(limit));
            sensors
                && limits
                && self
                    .cpu_policy
                    .is_none_or(|policy| context.start.cpu_policy == Some(policy))
                && self
                    .tuning_owners
                    .is_none_or(|owners| context.start.tuning_owners == Some(owners))
                && inside(context.start.cpu_mc, self.cpu_low_mc, self.cpu_high_mc)
                && inside(context.start.gpu_mc, self.gpu_low_mc, self.gpu_high_mc)
        })
    }
}

/// Whether every attempt started inside the band a confirmation's rule froze; without a band there is nothing to hold
/// them to.
pub fn admitted(
    rule: Option<&super::pilot_rule::FrozenConfirmationRule>,
    contexts: impl IntoIterator<Item = Option<ThermalContext>>,
) -> bool {
    rule.and_then(|rule| rule.thermal_band)
        .is_none_or(|band| contexts.into_iter().all(|context| band.admits(context)))
}

impl ThermalContext {
    /// A cool, steady attempt, for fixtures whose subject is not heat.
    #[cfg(test)]
    pub(crate) fn steady_fixture() -> Option<Self> {
        let at = |cpu, gpu| ThermalReading {
            cpu_mc: Some(cpu),
            gpu_mc: Some(gpu),
            ..Default::default()
        };
        Some(Self {
            start: at(55_000, 48_000),
            end: at(72_000, 62_000),
            limit: ThermalReading::default(),
        })
    }
}

#[cfg(test)]
#[path = "thermal_tests.rs"]
mod tests;

/// What the GPU's hotspot (`junction`) channel says. The `edge` channel the study bands use runs cooler than the
/// junction under load, so the junction's own critical temperature is the limit that is actually reached first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Junction {
    /// No amdgpu device reports a junction channel: nothing to hold the machine to beyond the edge channel.
    NotReported,
    /// Every junction channel is away from its own critical temperature.
    Clear,
    /// A junction channel is within `LIMIT_MARGIN_MC` of its critical temperature (or of the fallback ceiling when it
    /// reports none).
    NearLimit,
    /// A junction channel exists but cannot be read: never read as cool.
    Unreadable,
}

pub fn junction(hwmon_root: &Path) -> Junction {
    let Ok(entries) = std::fs::read_dir(hwmon_root) else {
        return Junction::NotReported;
    };
    let mut result = Junction::NotReported;
    for dir in entries.flatten().map(|entry| entry.path()) {
        if std::fs::read_to_string(dir.join("name")).is_ok_and(|name| name.trim() != "amdgpu") {
            continue;
        }
        for channel in 1..=8 {
            let label = std::fs::read_to_string(dir.join(format!("temp{channel}_label")));
            if label
                .map(|label| label.trim() != "junction")
                .unwrap_or(true)
            {
                continue;
            }
            let Some(value) = temperature(&dir, &format!("temp{channel}_input")) else {
                return Junction::Unreadable;
            };
            let limit = temperature(&dir, &format!("temp{channel}_crit"));
            let near = match limit {
                Some(limit) => value >= limit.saturating_sub(LIMIT_MARGIN_MC),
                None => value >= GPU_CEILING_MC,
            };
            if near {
                return Junction::NearLimit;
            }
            result = Junction::Clear;
        }
    }
    result
}
