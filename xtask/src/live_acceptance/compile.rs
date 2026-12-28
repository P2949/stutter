//! The bounded duty cycle of the CPU-load burst, and the controlled build used by the service acceptance: a `make`
//! parent with busy `cc1` children.
use std::{
    path::Path,
    process::{Child, Command},
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};

/// The longest a withdrawal or the deadline goes unnoticed while the burst rests.
const POLL: Duration = Duration::from_millis(10);

/// The clock and the two ways a duty cycle spends time.
pub(crate) trait Pace {
    fn now(&mut self) -> Duration;
    fn spin(&mut self);
    fn rest(&mut self, time: Duration);
}

pub(crate) struct RealPace(Instant);

impl RealPace {
    pub(crate) fn new() -> Self {
        Self(Instant::now())
    }
}

impl Pace for RealPace {
    fn now(&mut self) -> Duration {
        self.0.elapsed()
    }
    fn spin(&mut self) {
        std::hint::black_box(0_u64);
    }
    fn rest(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// Hold the CPU for `burst` of every `period` until `total` has passed. Neither phase runs past the end, and a
/// withdrawal ends either one, as an error: an interrupted load is not a completed one (A50-02).
pub(crate) fn duty_cycle(
    pace: &mut dyn Pace,
    stopped: &dyn Fn() -> bool,
    burst: Duration,
    period: Duration,
    total: Duration,
) -> anyhow::Result<()> {
    let end = pace.now() + total;
    loop {
        ensure!(
            !stopped(),
            "the CPU load was withdrawn while it ran: the platform-health decision changed"
        );
        let start = pace.now();
        if start >= end {
            return Ok(());
        }
        let burst_end = (start + burst).min(end);
        while pace.now() < burst_end && !stopped() {
            pace.spin();
        }
        let rest_end = (start + period).min(end);
        while !stopped() {
            let left = rest_end.saturating_sub(pace.now());
            if left.is_zero() {
                break;
            }
            pace.rest(left.min(POLL));
        }
    }
}

/// Children that are killed and reaped however the parent leaves.
struct Jobs(Vec<Child>);

impl Drop for Jobs {
    fn drop(&mut self) {
        for job in &mut self.0 {
            let _ = job.kill();
            let _ = job.wait();
        }
    }
}

/// How long past their own duration the children may take before they count as stalled.
const STALL_GRACE: Duration = Duration::from_secs(30);

/// Start `jobs` children and see each one succeed. A child that cannot be started or fails, one still running after
/// `limit`, or a withdrawn admission ends the batch with an error and leaves no child behind. Should this process be
/// lost instead, each child still ends at its own duration, under its own admission.
fn supervise(
    jobs: u32,
    limit: Duration,
    spawn: &mut dyn FnMut() -> std::io::Result<Child>,
    stopped: &dyn Fn() -> bool,
) -> anyhow::Result<()> {
    let mut running = Jobs(Vec::new());
    for _ in 0..jobs {
        ensure!(
            !stopped(),
            "the CPU load was withdrawn before it all started"
        );
        running.0.push(spawn().context("start a compiler job")?);
    }
    let started = Instant::now();
    while !running.0.is_empty() {
        ensure!(
            started.elapsed() < limit,
            "a compiler job is still running after {limit:?}"
        );
        ensure!(
            !stopped(),
            "the CPU load was withdrawn while it ran: the platform-health decision changed"
        );
        let mut index = 0;
        while index < running.0.len() {
            match running.0[index].try_wait()? {
                Some(status) if status.success() => {
                    // Already reaped by `try_wait`; `wait` returns that status.
                    running.0.remove(index).wait()?;
                }
                Some(status) => bail!("a compiler job failed: {status}"),
                None => index += 1,
            }
        }
        crate::live_acceptance::watch::pause(POLL)?;
    }
    Ok(())
}

/// A controlled build: this process (run under the name `make`) keeps `jobs` compiler children
/// busy for `seconds`. The children are copies of this binary named by the caller (`cc1`).
pub fn compile(child: &Path, jobs: u32, seconds: u64) -> anyhow::Result<()> {
    ensure!(
        (1..=16).contains(&jobs) && (1..=3_600).contains(&seconds),
        "invalid compile parameters"
    );
    let admission = crate::pressure_gate::admit("the synthetic compile load")?;
    supervise(
        jobs,
        Duration::from_secs(seconds) + STALL_GRACE,
        &mut || {
            Command::new(child)
                .args(["live-burst", "--burst-ms", "18", "--period-ms", "20"])
                .args(["--seconds", &seconds.to_string()])
                .spawn()
        },
        &|| admission.stopped(),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// Time moves only when the cycle spends it.
    struct Stepped<'a>(&'a Cell<Duration>);

    impl Pace for Stepped<'_> {
        fn now(&mut self) -> Duration {
            self.0.get()
        }
        fn spin(&mut self) {
            self.0.set(self.0.get() + MS);
        }
        fn rest(&mut self, time: Duration) {
            self.0.set(self.0.get() + time);
        }
    }

    fn run(burst: u32, period: u32, total: u32, withdrawn_at: u32) -> (bool, Duration) {
        let clock = Cell::new(Duration::ZERO);
        let done = duty_cycle(
            &mut Stepped(&clock),
            &|| clock.get() >= MS * withdrawn_at,
            MS * burst,
            MS * period,
            MS * total,
        );
        (done.is_ok(), clock.get())
    }

    #[test]
    fn neither_phase_runs_past_the_end_and_a_withdrawal_ends_either_one() {
        assert_eq!(run(18, 20, 5, u32::MAX), (true, MS * 5));
        assert_eq!(run(2, 900, 30, u32::MAX), (true, MS * 30));
        // Withdrawn during a long burst, and during a long rest.
        assert_eq!(run(800, 900, 2_000, 3), (false, MS * 3));
        let (done, at) = run(1, 900, 2_000, 25);
        assert!(!done && at >= MS * 25 && at <= MS * 35, "{at:?}");
    }

    fn shell(script: &'static str) -> impl FnMut() -> std::io::Result<Child> {
        move || Command::new("sh").args(["-c", script]).spawn()
    }

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn a_stalled_child_ends_the_batch_and_is_killed() {
        let started = Instant::now();
        let mut stalled = || Command::new("sleep").arg("30").spawn();
        let error = supervise(2, MS * 100, &mut stalled, &|| false).unwrap_err();
        assert!(error.to_string().contains("still running"), "{error:#}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_batch_succeeds_only_when_every_child_does_and_leaves_none_behind() {
        let admitted = || false;
        assert!(supervise(3, LONG, &mut shell("exit 0"), &admitted).is_ok());
        assert!(supervise(3, LONG, &mut shell("exit 3"), &admitted).is_err());
        // The second spawn fails: the first child is killed, not waited out.
        let started = Instant::now();
        let mut spawned = 0;
        let mut partial = || {
            spawned += 1;
            if spawned > 1 {
                return Err(std::io::Error::other("no more processes"));
            }
            Command::new("sleep").arg("30").spawn()
        };
        assert!(supervise(3, LONG, &mut partial, &admitted).is_err());
        // Withdrawn while the children run.
        let asked = Cell::new(0);
        let withdrawn = || {
            asked.set(asked.get() + 1);
            asked.get() > 4
        };
        let mut sleepers = || Command::new("sleep").arg("30").spawn();
        assert!(supervise(2, LONG, &mut sleepers, &withdrawn).is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
