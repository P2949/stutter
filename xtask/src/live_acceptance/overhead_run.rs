//! One measured run for the overhead suite: starting `record`, knowing when its probes are
//! attached, and timing the disposable workload's window inside the profiled time.
use stutter::api::PROBES_ATTACHED_LOG_TARGET;

use super::{overhead_external::Measured, *};

/// How long the disposable workload's window lasts. It opens when the profiler reports its probes attached and is
/// short enough that a poll closes it before a profiler of that duration can exit. The profiler-disabled baseline
/// measures a window of the same length.
pub(super) fn window_length(seconds: u64) -> Duration {
    Duration::from_secs(seconds).saturating_sub(Duration::from_millis(500))
}

/// How long the disposable workload outlives the profiling duration, which bounds how slow an attach may be.
const ATTACH_ALLOWANCE_SECONDS: u64 = 15;

/// How long the profiler-disabled baseline runs before its window opens.
const BASELINE_WARMUP: Duration = Duration::from_secs(2);

pub(super) fn probes_attached(stderr: &str) -> bool {
    stderr.contains(PROBES_ATTACHED_LOG_TARGET)
}

/// Starts `record` on the tree of `pid`, writing under `dir`.
pub(super) fn spawn_record(
    binary: &Path,
    dir: &Path,
    pid: u32,
    seconds: u64,
    flags: &[String],
) -> anyhow::Result<OwnedChild> {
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
    record.push(dir.join("recording").to_string_lossy().into_owned());
    record.extend(flags.iter().cloned());
    Ok(OwnedChild(
        Command::new(binary)
            .args(&record)
            .env(
                "RUST_LOG",
                format!("error,{PROBES_ATTACHED_LOG_TARGET}=info"),
            )
            .stdout(fs::File::create(dir.join("record.stdout"))?)
            .stderr(fs::File::create(dir.join("record.stderr"))?)
            .spawn()?,
    ))
}

pub(super) fn wait_until_attached(profiler: &mut OwnedChild, dir: &Path) -> anyhow::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(ATTACH_ALLOWANCE_SECONDS);
    while !probes_attached(&fs::read_to_string(dir.join("record.stderr"))?) {
        ensure!(
            profiler.0.try_wait()?.is_none() && Instant::now() < deadline,
            "record did not report its probes attached; see record.stderr"
        );
        crate::live_acceptance::watch::pause(Duration::from_millis(20))?;
    }
    Ok(())
}

/// Asks a still-running `record` to finish its session, and requires that it did so cleanly.
pub(super) fn stop_record(profiler: &mut OwnedChild) -> anyhow::Result<()> {
    if profiler.0.try_wait()?.is_none() {
        crate::ffi::signal_process(profiler.0.id(), libc::SIGINT);
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = profiler.0.try_wait()? {
            ensure!(
                status.success(),
                "record exited with {status}; see record.stderr"
            );
            return Ok(());
        }
        ensure!(Instant::now() < deadline, "record did not finish");
        crate::live_acceptance::watch::pause(Duration::from_millis(50))?;
    }
}

pub(super) fn read_profiler_sample(pid: u32) -> Option<(u64, f64)> {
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

pub(super) fn parse_progress(text: &str) -> anyhow::Result<(u64, u64)> {
    let (millis, iterations) = text.split_once(' ').context("workload progress")?;
    Ok((millis.parse()?, iterations.parse()?))
}

/// Iterations per second between two published samples.
pub(super) fn window_throughput(start: (u64, u64), end: (u64, u64)) -> anyhow::Result<f64> {
    let millis = end.0.saturating_sub(start.0);
    ensure!(millis > 0, "the measured window holds no workload progress");
    Ok(end.1.saturating_sub(start.1) as f64 * 1_000.0 / millis as f64)
}

/// One run of the harness' own CPU-pinned workload, measured over a window inside the profiled time.
pub(super) fn measure_disposable(
    record: Option<(&Path, &[String])>,
    game: &Path,
    cpu: u32,
    dir: &Path,
    seconds: u64,
) -> anyhow::Result<Measured> {
    let ready = dir.join("workload-ready.json");
    let workload_seconds = seconds + ATTACH_ALLOWANCE_SECONDS;
    let mut child = OwnedChild(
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
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready.exists() {
        ensure!(
            child.0.try_wait()?.is_none() && Instant::now() < deadline,
            "workload not ready"
        );
        crate::live_acceptance::watch::pause(Duration::from_millis(20))?;
    }
    let (pid, ticks) = (child.0.id(), start_ticks(child.0.id())?);
    // The window opens once the profiler's probes are attached and closes just short of the requested duration,
    // before the profiler can have finished: its attach and exit are not part of the comparison.
    let length = window_length(seconds);
    let (mut window_start, mut window_stop) = (None, None);
    let mut closes = None;
    let mut last = None;
    let started = Instant::now();
    match record {
        None => {
            crate::live_acceptance::watch::pause(BASELINE_WARMUP)?;
            window_start = Some(read_progress(&ready)?);
            crate::live_acceptance::watch::pause(length)?;
            window_stop = Some(read_progress(&ready)?);
            ensure_workload_alive(&mut child)?;
        }
        Some((binary, flags)) => {
            let mut profiler = spawn_record(binary, dir, pid, seconds, flags)?;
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
                if window_start.is_none()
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
    }
    let wall = started.elapsed().as_secs_f64();
    let limit = Instant::now() + Duration::from_secs(workload_seconds + 10);
    while child.0.try_wait()?.is_none() {
        ensure!(Instant::now() < limit, "workload did not finish");
        crate::live_acceptance::watch::pause(Duration::from_millis(50))?;
    }
    // A profiler that finished before the window closed leaves no throughput rather than a shorter window.
    let (Some(start), Some(stop)) = (window_start, window_stop) else {
        anyhow::bail!("the profiler finished before the measured window closed");
    };
    Ok(Measured {
        throughput: window_throughput(start, stop)?,
        profiler: last,
        wall,
        seconds: seconds as f64,
        pid,
        start_ticks: ticks,
    })
}
