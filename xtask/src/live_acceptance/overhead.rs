//! Profiler overhead characterization (A..F probe sets), repeated and counterbalanced
//! with the project's own order mechanism (`tune --order`). Unavailable probe sets are
//! reported as DEGRADED, never synthesized, and no acceptable-overhead target is chosen:
//! results are bounded claims tied to workload, kernel, probe set, commit and variation.
use std::os::unix::fs::PermissionsExt;

use stutter::api::{
    PROBES_ATTACHED_LOG_TARGET,
    autotune::runnable_signals_for_target,
    recorder::{IntervalRecord, SessionFile},
};

use super::{
    evidence::LiveAcceptanceSuite, overhead_external::ExternalWorkload, overhead_rounds, *,
};

pub(super) const CONFIGS: [(&str, &str); 6] = [
    ("A", "profiler disabled"),
    ("B", "scheduler core only"),
    ("C", "scheduler + IRQ"),
    ("D", "scheduler + block I/O"),
    ("E", "scheduler + display/GPU evidence"),
    ("F", "full currently supported observation set"),
];
const BASE: [&str; 5] = [
    "--no-hwmon",
    "--no-cpu-freq",
    "--no-faults",
    "--no-block-io",
    "--no-stat-wait",
];

/// `record` flags for a configuration; `None` means no profiler process at all.
pub(super) fn record_flags(id: &str, irq: Option<u32>) -> anyhow::Result<Option<Vec<String>>> {
    let base = BASE
        .iter()
        .map(|flag| (*flag).to_owned())
        .collect::<Vec<_>>();
    let swap = |flags: Vec<String>, remove: &[&str], add: &[&str]| {
        flags
            .into_iter()
            .filter(|flag| !remove.contains(&flag.as_str()))
            .chain(add.iter().map(|flag| (*flag).to_owned()))
            .collect::<Vec<_>>()
    };
    let irq_flags = |flags: Vec<String>| -> anyhow::Result<Vec<String>> {
        let irq = irq.context("no IRQ with activity available for the IRQ probe set")?;
        Ok(flags
            .into_iter()
            .chain([
                "--irq-latency".to_owned(),
                "--irq".to_owned(),
                irq.to_string(),
            ])
            .collect())
    };
    Ok(match id {
        "A" => None,
        "B" => Some(base),
        "C" => Some(irq_flags(base)?),
        "D" => Some(swap(base, &["--no-block-io"], &["--block-io"])),
        "E" => Some(swap(
            base,
            &["--no-hwmon"],
            &["--hwmon", "--gpu-engine-sampling"],
        )),
        "F" => {
            let all = swap(
                base,
                &BASE,
                &[
                    "--hwmon",
                    "--cpu-freq",
                    "--faults",
                    "--block-io",
                    "--stat-wait",
                    "--runtime-slices",
                ],
            );
            Some(irq_flags(all)?)
        }
        other => anyhow::bail!("unknown overhead configuration {other}"),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Stats {
    pub n: usize,
    pub median: f64,
    pub min: f64,
    pub max: f64,
    pub q1: f64,
    pub q3: f64,
}

fn quantile(sorted: &[f64], fraction: f64) -> f64 {
    let position = fraction * (sorted.len() - 1) as f64;
    let (low, high) = (position.floor() as usize, position.ceil() as usize);
    sorted[low] + (sorted[high] - sorted[low]) * (position - low as f64)
}

pub(super) fn summarize(values: &[f64]) -> Option<Stats> {
    if values.is_empty() || values.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    Some(Stats {
        n: sorted.len(),
        median: quantile(&sorted, 0.5),
        min: sorted[0],
        max: sorted[sorted.len() - 1],
        q1: quantile(&sorted, 0.25),
        q3: quantile(&sorted, 0.75),
    })
}

/// Throughput change relative to the profiler-disabled median (positive = slower).
pub(super) fn throughput_overhead_percent(disabled_median: f64, median: f64) -> Option<f64> {
    (disabled_median > 0.0).then(|| (disabled_median - median) / disabled_median * 100.0)
}

pub(super) fn cpu_percent(cpu_ticks: u64, wall_seconds: f64, ticks_per_second: f64) -> f64 {
    cpu_ticks as f64 / ticks_per_second / wall_seconds * 100.0
}

#[derive(Clone, Debug)]
pub(super) struct Sample {
    pub throughput: f64,
    /// The profiler ran for too little of the run that `throughput` divides by to show its cost.
    pub partly_profiled: bool,
    pub profiler_cpu_percent: Option<f64>,
    pub profiler_rss_kib: Option<f64>,
    pub event_rate: Option<f64>,
    pub drops: Option<f64>,
    pub write_errors: Option<f64>,
    pub runnable_p99_ns: Option<f64>,
    pub runnable_over_5ms_rate: Option<f64>,
}

fn discover_irq() -> Option<u32> {
    fs::read_to_string("/proc/interrupts")
        .ok()?
        .lines()
        .skip(1)
        .find_map(|line| {
            let mut parts = line.split_whitespace();
            let irq = parts.next()?.strip_suffix(':')?.parse::<u32>().ok()?;
            parts
                .next()?
                .parse::<u64>()
                .ok()
                .filter(|count| *count > 0)
                .map(|_| irq)
        })
}

fn clock_ticks() -> f64 {
    // SAFETY-free: USER_HZ is 100 on every Linux ABI this suite supports; recorded below.
    100.0
}

fn read_profiler_sample(pid: u32) -> Option<(u64, f64)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .collect::<Vec<_>>();
    let ticks = fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?;
    let rss = fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| {
            value
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse::<f64>()
                .ok()
        })?;
    Some((ticks, rss))
}

/// A profiled run is only valid if its workload was still running for the entire profiling
/// window: any exit before the profiler finished (successful or not) rejects the sample.
pub(super) fn ensure_workload_alive(workload: &mut OwnedChild) -> anyhow::Result<()> {
    if let Some(status) = workload.0.try_wait()? {
        anyhow::bail!(
            "workload exited ({status}) before the profiling window ended; a measured run must \
             outlive the window"
        );
    }
    Ok(())
}

/// `(milliseconds, iterations)` as last published by the disposable workload.
fn read_progress(ready: &Path) -> anyhow::Result<(u64, u64)> {
    let path = ready.with_extension("progress");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !path.exists() {
        ensure!(Instant::now() < deadline, "workload published no progress");
        crate::live_acceptance::watch::pause(Duration::from_millis(20))?;
    }
    parse_progress(&fs::read_to_string(path)?)
}

fn parse_progress(text: &str) -> anyhow::Result<(u64, u64)> {
    let (millis, iterations) = text.split_once(' ').context("workload progress")?;
    Ok((millis.parse()?, iterations.parse()?))
}

/// How long the disposable workload's window lasts. It opens when the profiler reports its probes attached and is
/// short enough that a poll closes it before a profiler of that duration can exit. The profiler-disabled baseline
/// measures a window of the same length.
fn window_length(seconds: u64) -> Duration {
    Duration::from_secs(seconds).saturating_sub(Duration::from_millis(500))
}

/// How long the disposable workload outlives the profiling duration, which bounds how slow an attach may be.
const ATTACH_ALLOWANCE_SECONDS: u64 = 15;

/// How long the profiler-disabled baseline runs before its window opens.
const BASELINE_WARMUP: Duration = Duration::from_secs(2);

fn probes_attached(stderr: &str) -> bool {
    stderr.contains(PROBES_ATTACHED_LOG_TARGET)
}

/// Iterations per second between two published samples.
fn window_throughput(start: (u64, u64), end: (u64, u64)) -> anyhow::Result<f64> {
    let millis = end.0.saturating_sub(start.0);
    ensure!(millis > 0, "the measured window holds no workload progress");
    Ok(end.1.saturating_sub(start.1) as f64 * 1_000.0 / millis as f64)
}

/// The workload one profiler configuration is measured against.
#[derive(Clone, Copy)]
pub(super) enum Workload<'a> {
    /// The harness' own CPU-pinned synthetic game-path workload (`controlled_real`).
    Disposable { game: &'a Path, cpu: u32 },
    /// An operator-supplied repeatable fixed-work command (`real_workload`).
    External(&'a ExternalWorkload),
}

pub(super) fn run_one(
    binary: &Path,
    workload: Workload<'_>,
    dir: &Path,
    flags: Option<&[String]>,
    seconds: u64,
) -> anyhow::Result<Sample> {
    fs::create_dir_all(dir)?;
    let ready = dir.join("workload-ready.json");
    let workload_seconds = seconds + ATTACH_ALLOWANCE_SECONDS;
    let workload_started = Instant::now();
    let mut child = match workload {
        Workload::Disposable { game, cpu } => OwnedChild(
            Command::new("taskset")
                .args(["-c", &cpu.to_string()])
                .arg(game)
                .args([
                    "live-workload",
                    "--seconds",
                    &workload_seconds.to_string(),
                    "--ready",
                ])
                .arg(&ready)
                .stdout(Stdio::null())
                .stderr(fs::File::create(dir.join("workload.stderr"))?)
                .unprivileged()
                .spawn()?,
        ),
        Workload::External(external) => external.spawn()?,
    };
    if matches!(workload, Workload::Disposable { .. }) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready.exists() {
            ensure!(
                child.0.try_wait()?.is_none() && Instant::now() < deadline,
                "workload not ready"
            );
            crate::live_acceptance::watch::pause(Duration::from_millis(20))?;
        }
    }
    let (pid, ticks) = (child.0.id(), start_ticks(child.0.id())?);
    let mut last = None;
    let recordings = dir.join("recording");
    // The disposable workload's window opens once the profiler's probes are attached and closes just short of the
    // requested duration, before the profiler can have finished: its attach and exit are not part of the comparison.
    let disposable = matches!(workload, Workload::Disposable { .. });
    let length = window_length(seconds);
    let (mut window_start, mut window_stop) = (None, None);
    let mut closes = None;
    let started = Instant::now();
    if flags.is_none() && disposable {
        crate::live_acceptance::watch::pause(BASELINE_WARMUP)?;
        window_start = Some(read_progress(&ready)?);
        crate::live_acceptance::watch::pause(length)?;
        window_stop = Some(read_progress(&ready)?);
        ensure_workload_alive(&mut child)?;
    }
    if let Some(flags) = flags {
        let mut record = args(&[
            "record",
            "--tree-pid",
            &pid.to_string(),
            "--duration",
            &seconds.to_string(),
            "--summary-ms",
            "250",
            "--out-dir",
        ]);
        record.push(recordings.to_string_lossy().into_owned());
        record.extend(flags.iter().cloned());
        let mut profiler = OwnedChild(
            Command::new(binary)
                .args(&record)
                .env("RUST_LOG", format!("{PROBES_ATTACHED_LOG_TARGET}=info"))
                .stdout(fs::File::create(dir.join("record.stdout"))?)
                .stderr(fs::File::create(dir.join("record.stderr"))?)
                .spawn()?,
        );
        let limit = Instant::now() + Duration::from_secs(seconds + 20);
        loop {
            let record = &mut profiler.0;
            if let Some(status) = record.try_wait()? {
                ensure!(
                    status.success(),
                    "record exited with {status}; see record.stderr"
                );
                break;
            }
            // The workload must be alive for the whole profiling window.
            ensure_workload_alive(&mut child)?;
            if let Some(sample) = read_profiler_sample(record.id()) {
                last = Some(sample);
            }
            if disposable
                && window_start.is_none()
                && probes_attached(&fs::read_to_string(dir.join("record.stderr"))?)
            {
                window_start = Some(read_progress(&ready)?);
                closes = Some(Instant::now() + length);
            }
            if window_stop.is_none() && closes.is_some_and(|at| Instant::now() >= at) {
                window_stop = Some(read_progress(&ready)?);
            }
            ensure!(Instant::now() < limit, "record did not finish");
            crate::live_acceptance::watch::pause(Duration::from_millis(100))?;
        }
        ensure_workload_alive(&mut child)?;
    }
    let wall = started.elapsed().as_secs_f64();
    // A profiler that finished before the window closed leaves no throughput rather than a shorter window.
    let window = match (window_start, window_stop) {
        (Some(start), Some(stop)) => Some(window_throughput(start, stop)?),
        _ => None,
    };
    let mut partly_profiled = false;
    let throughput = match workload {
        Workload::Disposable { .. } => {
            let limit = Instant::now() + Duration::from_secs(workload_seconds + 10);
            while child.0.try_wait()?.is_none() {
                ensure!(Instant::now() < limit, "workload did not finish");
                crate::live_acceptance::watch::pause(Duration::from_millis(50))?;
            }
            window.context("the profiler finished before the measured window closed")?
        }
        // Fixed work: throughput is work units over the whole run's elapsed time.
        Workload::External(external) => {
            external.wait(&mut child)?;
            let elapsed = workload_started.elapsed().as_secs_f64();
            partly_profiled = flags.is_some() && !covers_run(seconds, elapsed);
            external.throughput(elapsed)
        }
    };
    let mut sample = Sample {
        throughput,
        partly_profiled,
        profiler_cpu_percent: last.map(|(ticks, _)| cpu_percent(ticks, wall, clock_ticks())),
        profiler_rss_kib: last.map(|(_, rss)| rss),
        event_rate: None,
        drops: None,
        write_errors: None,
        runnable_p99_ns: None,
        runnable_over_5ms_rate: None,
    };
    if flags.is_some() {
        let recording = evidence::recording_dir(&recordings)?;
        let session: SessionFile =
            serde_json::from_slice(&fs::read(recording.join("session.json"))?)?;
        let records = fs::read_to_string(recording.join("interval.json"))?
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(serde_json::from_str::<IntervalRecord>)
            .collect::<Result<Vec<_>, _>>()?;
        let events = records
            .iter()
            .filter(|r| r.process_pid == Some(pid))
            .map(|r| r.samples)
            .sum::<u64>();
        sample.event_rate = Some(events as f64 / seconds as f64);
        let drops = serde_json::to_value(&session.core.drop_counters)?;
        sample.drops = Some(drops.as_object().map_or(0.0, |m| {
            m.values().filter_map(Value::as_u64).sum::<u64>() as f64
        }));
        sample.write_errors = Some(session.core.event_stream_write_errors as f64);
        let signals = runnable_signals_for_target(&records, pid, ticks);
        sample.runnable_p99_ns = signals.runnable_latency_p99_ns.map(|v| v as f64);
        sample.runnable_over_5ms_rate = signals
            .runnable_over_5ms
            .zip(signals.runnable_samples.filter(|s| *s > 0))
            .map(|(over, samples)| over as f64 / samples as f64);
    }
    Ok(sample)
}

fn series(samples: &[&Sample], select: fn(&Sample) -> Option<f64>) -> Value {
    let values = samples.iter().filter_map(|s| select(s)).collect::<Vec<_>>();
    match summarize(&values) {
        Some(s) => json!({"n":s.n,"median":s.median,"min":s.min,"max":s.max,"q1":s.q1,"q3":s.q3}),
        None => Value::Null,
    }
}

/// Whether a profile of `seconds` covers enough of a run of `elapsed` seconds that the run's throughput shows the
/// profiler's cost rather than diluting it.
fn covers_run(seconds: u64, elapsed: f64) -> bool {
    seconds as f64 >= 0.95 * elapsed
}

/// A probe set that completed some rounds and lost others means the suite did not do what it set out to.
fn partly_completed(completed: &[usize], rounds: u32) -> bool {
    completed
        .iter()
        .any(|&runs| runs > 0 && runs != rounds as usize)
}

/// A probe set is PASS only when it completed every round: a set that lost one is not comparable with the complete
/// baselines, so it is DEGRADED, never a PASS and never silently a smaller sample.
fn set_status(completed: usize, rounds: u32) -> &'static str {
    if completed == rounds as usize {
        "PASS"
    } else {
        "DEGRADED"
    }
}

pub(super) fn run(
    root: &Path,
    out: &Path,
    binary: &Path,
    seconds: u64,
    rounds: u32,
    seed: Option<u64>,
    mut external: Option<ExternalWorkload>,
) -> anyhow::Result<()> {
    ensure!(cfg!(target_os = "linux"), "live acceptance requires Linux");
    let evidence_kind = if external.is_some() {
        "real_workload"
    } else {
        "controlled_real"
    };
    fs::create_dir(out).context("acceptance output must be a new directory")?;
    let out = fs::canonicalize(out)?;
    let binary = root.join(binary);
    fs::write(
        out.join("acceptance.toml"),
        "# Isolated overhead defaults.\n",
    )?;
    let mut stage = "preflight";
    let mut lost_rounds = false;
    let mut cases = Vec::new();
    let result = (|| -> anyhow::Result<Value> {
        evidence::metadata_with_kind(
            root,
            &out,
            &binary,
            LiveAcceptanceSuite::Overhead,
            evidence_kind,
        )?;
        command(
            &binary,
            &args(&["doctor", "--json"]),
            &out,
            "doctor",
            Duration::from_secs(15),
        )?;
        let doctor: Value = serde_json::from_slice(&fs::read(out.join("doctor.stdout"))?)?;
        ensure!(
            doctor["overall"] == "Pass" || doctor["overall"] == "Warn",
            "doctor preflight failed"
        );
        let cpu = allowed_cpu()?;
        let irq = discover_irq();
        let game = if external.is_none() {
            let dir = out.join("steamapps/common/StutterOverhead");
            fs::create_dir_all(&dir)?;
            let target = dir.join("StutterOverhead");
            fs::copy(std::env::current_exe()?, &target)?;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
            Some(target)
        } else {
            None
        };
        let warm_up_seconds = match external.as_mut() {
            Some(workload) => Some(workload.warm_up(&out.join("warm-up"), seconds)?),
            None => None,
        };
        let workload_identity = match &external {
            Some(workload) => workload.identity()?,
            None => json!({"label":"disposable game-path workload","declared_by":"harness"}),
        };
        stage = "runs";
        let overhead_rounds::Rounds {
            samples,
            degraded,
            order_log,
        } = overhead_rounds::run_rounds(rounds, seed, |round, position, id| {
            let flags = record_flags(id, irq)?;
            let dir = out.join(format!("runs/round{round:02}-pos{position}-{id}"));
            let workload = match (&external, &game) {
                (Some(external), _) => Workload::External(external),
                (None, Some(game)) => Workload::Disposable { game, cpu },
                (None, None) => anyhow::bail!("no workload configured"),
            };
            run_one(&binary, workload, &dir, flags.as_deref(), seconds)
        })?;
        stage = "analysis";
        ensure!(
            samples[0].len() == rounds as usize && samples[1].len() == rounds as usize,
            "the profiler-disabled and scheduler-core baselines must complete every round: {degraded:?}"
        );
        let disabled = summarize(&samples[0].iter().map(|s| s.throughput).collect::<Vec<_>>())
            .context("baseline throughput")?;
        let mut configs = Vec::new();
        let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")?
            .trim()
            .to_owned();
        for (index, (id, label)) in CONFIGS.iter().enumerate() {
            let refs = samples[index].iter().collect::<Vec<_>>();
            if refs.is_empty() {
                configs.push(
                    json!({"id":id,"label":label,"status":"DEGRADED","reason":degraded.get(id)}),
                );
                continue;
            }
            let status = set_status(refs.len(), rounds);
            if status == "PASS" {
                cases.push(json!({"name":id,"status":"PASS"}));
            }
            let throughput = series(&refs, |s| Some(s.throughput));
            let median = throughput["median"].as_f64().unwrap_or(0.0);
            let overhead = throughput_overhead_percent(disabled.median, median)
                .filter(|_| !refs.iter().any(|sample| sample.partly_profiled));
            configs.push(json!({"id":id,"label":label,"status":status,"runs":refs.len(),
                "reason":degraded.get(id),
                "workload_throughput_iterations_per_s":throughput,"throughput_overhead_percent_vs_disabled":overhead,
                "profiler_cpu_percent":series(&refs, |s| s.profiler_cpu_percent),
                "profiler_rss_kib":series(&refs, |s| s.profiler_rss_kib),
                "events_per_s":series(&refs, |s| s.event_rate),
                "dropped_events":series(&refs, |s| s.drops),
                "artifact_write_errors":series(&refs, |s| s.write_errors),
                "runnable_p99_ns":series(&refs, |s| s.runnable_p99_ns),
                "runnable_over_5ms_rate":series(&refs, |s| s.runnable_over_5ms_rate),
                "bounded_claim":format!("On kernel {kernel} with probe set '{label}', median workload throughput differs by {} % versus profiler-disabled (IQR {:.0}-{:.0} iterations/s, n={}); no acceptable-overhead target is asserted",
                    overhead.map_or("n/a".to_owned(), |v| format!("{v:.2}")),
                    throughput["q1"].as_f64().unwrap_or(0.0), throughput["q3"].as_f64().unwrap_or(0.0), refs.len())}));
        }
        lost_rounds = partly_completed(
            &samples.iter().map(|set| set.len()).collect::<Vec<_>>(),
            rounds,
        );
        Ok(
            json!({"workload":workload_identity,"warm_up_seconds":warm_up_seconds,
            "cache_policy":"same workload, settings and scene in every run; one unmeasured warm-up run before the rounds; page cache not dropped by the harness",
            "configurations":configs,"rounds":rounds,"seconds":seconds,
            "order_strategy":seed.map_or("alternating".to_owned(), |s| format!("seed:{s}")),"order":order_log,
            "irq_used":irq,"clock_ticks_per_second":clock_ticks(),"degraded":degraded}),
        )
    })();
    let status = if result.is_ok() && !lost_rounds {
        "PASS"
    } else if stage == "preflight" {
        "BLOCKED"
    } else {
        "FAIL"
    };
    let receipt = json!({"schema_version":1,"status":status,"stage":stage,"evidence_kind":evidence_kind,"cases":cases,
    "measurements":result.as_ref().ok(),"error":result.as_ref().err().map(|e| format!("{e:#}")),
    "scope":if external.is_some() {
        "profiler overhead on an operator-declared repeatable fixed-work real workload (throughput = work units over elapsed time); counterbalanced repeated runs; profiler side (CPU, RSS, event rate, drops, write errors) and workload side (throughput, runnable p99, >5 ms rate of the launched process)"
    } else {
        "profiler overhead on a single-CPU-pinned synthetic game-path workload; counterbalanced repeated runs; profiler side (CPU, RSS, event rate, drops, write errors) and workload side (throughput, runnable p99, >5 ms rate)"
    },
    "not_claimed":if external.is_some() {
        json!(["that the workload is representative (the operator declares it)","other workloads","frame-time metrics","any acceptable-overhead target","other kernels","DEGRADED probe sets are not measured","portable verified bundle until exported"])
    } else {
        json!(["overhead on real games or other workloads","frame-time metrics (the synthetic workload has none)","any acceptable-overhead target","other kernels","DEGRADED probe sets are not measured","portable verified bundle until exported"])
    }});
    evidence::write_result(&out, LiveAcceptanceSuite::Overhead, receipt)?;
    println!("{status}: overhead evidence {}", out.display());
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    use stutter::api::tune_recommendation::counterbalanced_order;

    use super::*;

    #[test]
    fn probe_sets_add_only_what_they_name() {
        assert!(record_flags("A", None).unwrap().is_none());
        let b = record_flags("B", None).unwrap().unwrap();
        assert!(b.contains(&"--no-block-io".to_owned()) && !b.contains(&"--block-io".to_owned()));
        let d = record_flags("D", None).unwrap().unwrap();
        assert!(d.contains(&"--block-io".to_owned()) && !d.contains(&"--no-block-io".to_owned()));
        assert!(d.contains(&"--no-hwmon".to_owned()));
        let c = record_flags("C", Some(9)).unwrap().unwrap();
        assert!(c.windows(2).any(|w| w == ["--irq", "9"]));
        // Unavailable probe sets are errors (-> DEGRADED), never fabricated.
        assert!(record_flags("C", None).is_err());
        assert!(record_flags("F", None).is_err());
        let f = record_flags("F", Some(9)).unwrap().unwrap();
        assert!(!f.iter().any(|flag| flag.starts_with("--no-")));
        assert!(record_flags("Z", None).is_err());
    }

    #[test]
    fn summary_statistics_and_overheads() {
        let stats = summarize(&[10.0, 20.0, 30.0, 40.0, 50.0]).unwrap();
        assert_eq!(
            (stats.n, stats.median, stats.q1, stats.q3),
            (5, 30.0, 20.0, 40.0)
        );
        assert!(summarize(&[]).is_none() && summarize(&[f64::NAN]).is_none());
        assert_eq!(throughput_overhead_percent(100.0, 97.5), Some(2.5));
        assert_eq!(throughput_overhead_percent(0.0, 1.0), None);
        assert!((cpu_percent(250, 10.0, 100.0) - 25.0).abs() < 1e-9);
    }

    #[test]
    fn a_short_profile_or_a_lost_round_is_not_reported_as_measured() {
        assert!(covers_run(60, 60.0));
        assert!(!covers_run(10, 300.0));
        assert!(!partly_completed(&[3, 3, 0], 3));
        assert!(partly_completed(&[3, 2], 3));
    }

    #[test]
    fn a_probe_set_that_lost_a_round_is_degraded_never_pass() {
        assert_eq!(set_status(3, 3), "PASS");
        assert_eq!(set_status(2, 3), "DEGRADED");
        assert_eq!(set_status(0, 3), "DEGRADED");
        // More runs than rounds is not a clean set either.
        assert_eq!(set_status(4, 3), "DEGRADED");
    }

    #[test]
    fn throughput_covers_only_the_measured_window() {
        let start = parse_progress("1000 500").unwrap();
        let end = parse_progress("3000 4500").unwrap();
        assert_eq!(window_throughput(start, end).unwrap(), 2_000.0);
        assert!(window_throughput(start, start).is_err());
        assert!(parse_progress("1000").is_err());
        let ms = Duration::from_millis;
        assert_eq!(window_length(30), ms(29_500));
        assert_eq!(window_length(4), ms(3_500));
    }

    #[test]
    fn the_window_waits_for_the_attach_line() {
        assert!(!probes_attached(""));
        assert!(!probes_attached("[WARN  stutter::session] slow attach\n"));
        assert!(probes_attached(
            "[INFO  stutter::probes_attached] probes_attached\n"
        ));
    }

    #[test]
    fn every_configuration_visits_every_position_equally_over_two_blocks() {
        let mut counts = [[0_u32; 6]; 6];
        for round in 1..=12 {
            for (position, index) in counterbalanced_order(CONFIGS.len(), round, None)
                .into_iter()
                .enumerate()
            {
                counts[index][position] += 1;
            }
        }
        assert!(counts.iter().flatten().all(|count| *count == 2));
        assert_ne!(
            counterbalanced_order(6, 1, Some(1)),
            counterbalanced_order(6, 1, Some(2))
        );
    }
}
