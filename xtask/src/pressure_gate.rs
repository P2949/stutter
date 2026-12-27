//! The gate every xtask tool that creates CPU load passes before it starts any (A47-01). The resident service enforces the
//! platform-health disposition itself; these operator tools have no guard state, so they answer the same question from the
//! kernel's machine-check history alone and are stricter: no reviewed baseline lifts it here. The reading, its bounds and
//! its fail-closed rules live with the resident probe.
use std::path::Path;

use anyhow::bail;

#[path = "gpu_gate.rs"]
pub mod gpu;

/// Fixed system locations, never `PATH`.
const JOURNALCTL: [&str; 2] = [
    "/run/current-system/sw/bin/journalctl",
    "/usr/bin/journalctl",
];

/// Refuse unless the machine-check history permits CPU-pressure work.
pub fn require_cpu_pressure_allowed(tool: &str) -> anyhow::Result<()> {
    // Unit tests of the load generators run on whatever host runs them; the reader and its rules are tested in `stutter`.
    if cfg!(test) {
        return Ok(());
    }
    let journalctl = JOURNALCTL
        .iter()
        .map(Path::new)
        .find(|path| path.exists())
        .unwrap_or(Path::new(JOURNALCTL[0]));
    if let Some(reason) = stutter::api::autotune::research::cpu_pressure_refusal_on_host(journalctl)
    {
        bail!(
            "{tool} creates CPU load and is withheld: {reason}. Only the owner lifts this; it is not lifted here"
        );
    }
    Ok(())
}

/// How often a running load generator asks again. The journal read stays out of the generator's own loop: a separate
/// thread asks and only raises a flag.
const RECHECK: std::time::Duration = std::time::Duration::from_secs(5);

type Check = std::sync::Arc<dyn Fn() -> anyhow::Result<()> + Send + Sync>;

/// A running load generator's standing admission: it exists only if the decision was positive when the load began, and its
/// flag rises as soon as a later decision is not, so the generator stops its own work (A47-01, A48-02).
pub struct Admission {
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Admission {
    pub fn stopped(&self) -> bool {
        self.stopped.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The same flag for a thread of the generator.
    pub fn flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.stopped.clone()
    }
}

/// Every producer of CPU load calls this before it creates any load and keeps the result for as long as it runs. A
/// producer reached from a smoke, a soak, the validation runner or an operator command passes through its own entry, so
/// no caller can start load without a current decision.
pub fn admit(tool: &str) -> anyhow::Result<Admission> {
    let tool = tool.to_owned();
    admit_with(
        std::sync::Arc::new(move || require_cpu_pressure_allowed(&tool)),
        RECHECK,
    )
}

fn admit_with(check: Check, interval: std::time::Duration) -> anyhow::Result<Admission> {
    // Before any load exists: a refusal here means nothing was started.
    check()?;
    let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watched = std::sync::Arc::downgrade(&stopped);
    std::thread::Builder::new()
        .name("pressure-admission".into())
        .spawn(move || {
            // The thread ends when the generator drops its admission.
            while let Some(flag) = watched.upgrade() {
                std::thread::sleep(interval);
                if let Err(error) = answered(&check, interval.saturating_mul(3)) {
                    eprintln!("the CPU load is no longer admitted: {error:#}");
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    return;
                }
            }
        })?;
    Ok(Admission { stopped })
}

/// The check's answer within `limit`. One that hangs or panics has not admitted the load, which would otherwise run on
/// to the end of its duration under a decision nobody is renewing.
fn answered(check: &Check, limit: std::time::Duration) -> anyhow::Result<()> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let check = check.clone();
    std::thread::Builder::new()
        .name("pressure-recheck".into())
        .spawn(move || {
            // The receiver is gone once the limit has passed.
            let _ = sender.send(check());
        })?;
    receiver
        .recv_timeout(limit)
        .map_err(|_| anyhow::anyhow!("the pressure decision did not answer in {limit:?}"))?
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicU32, Ordering},
        },
        time::{Duration, Instant},
    };

    use super::*;

    fn counting(refuse_from: u32) -> (Check, Arc<AtomicU32>) {
        let asked = Arc::new(AtomicU32::new(0));
        let seen = asked.clone();
        let check: Check = Arc::new(move || {
            let n = seen.fetch_add(1, Ordering::SeqCst) + 1;
            anyhow::ensure!(n < refuse_from, "a severe machine-check was recorded");
            Ok(())
        });
        (check, asked)
    }

    #[test]
    fn a_recheck_that_hangs_or_panics_withdraws_the_load() {
        for hang in [true, false] {
            let asked = Arc::new(AtomicU32::new(0));
            let check: Check = Arc::new(move || {
                if asked.fetch_add(1, Ordering::SeqCst) > 0 {
                    assert!(hang, "the check died");
                    std::thread::sleep(Duration::from_secs(30));
                }
                Ok(())
            });
            let admission = admit_with(check, Duration::from_millis(10)).unwrap();
            let started = Instant::now();
            while !admission.stopped() && started.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(admission.stopped(), "hang={hang}");
        }
    }

    /// Every route to a busy loop passes through a producer that asks first. A caller (smoke, soak, the validation runner,
    /// an operator command) reaches these only by running them, so no caller can start load without a decision.
    /// Production mode: the bypass for unit tests of a producer lives in `require_cpu_pressure_allowed`, not in these.
    #[test]
    fn every_cpu_load_producer_asks_before_it_starts_and_no_other_file_owns_a_busy_loop() {
        let producers = [
            (
                "production_smoke.rs",
                "fn run_inner(",
                "require_cpu_pressure_allowed(",
            ),
            (
                "live_acceptance/mod.rs",
                "pub fn burst(",
                "pressure_gate::admit(",
            ),
            (
                "live_acceptance/compile.rs",
                "pub fn compile(",
                "pressure_gate::admit(",
            ),
            (
                "live_acceptance/synthetic_workload.rs",
                "pub fn workload(",
                "pressure_gate::admit(",
            ),
            (
                "frame_clock_prototype.rs",
                "spin_threads > 0",
                "pressure_gate::admit(",
            ),
            (
                "validation_campaign/system_host/study.rs",
                "fn start_traffic(",
                "require_cpu_pressure_allowed(",
            ),
            (
                "validation_campaign/system_host.rs",
                "InterventionKind::SchedulerBurst =>",
                "require_cpu_pressure_allowed(",
            ),
        ];
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for (file, entry, gate) in producers {
            let text = std::fs::read_to_string(root.join(file)).unwrap();
            let body = text
                .split(entry)
                .nth(1)
                .unwrap_or_else(|| panic!("{file}: {entry}"));
            let window: String = body.chars().take(1_200).collect();
            assert!(
                window.contains(gate),
                "{file}: {entry} must call {gate} before it creates load"
            );
        }
        // The named busy thread exists in exactly one place.
        let mut owners = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs")
                    && std::fs::read_to_string(&path)
                        .unwrap()
                        .contains(concat!("\"accept", "-busy\""))
                {
                    owners.push(path.strip_prefix(&root).unwrap().to_owned());
                }
            }
        }
        owners.retain(|path| path != std::path::Path::new("pressure_gate.rs"));
        assert_eq!(
            owners,
            [std::path::PathBuf::from(
                "live_acceptance/synthetic_workload.rs"
            )]
        );
    }

    #[test]
    fn a_refusal_before_the_load_creates_no_admission_and_no_thread_work() {
        let (check, asked) = counting(1);
        assert!(admit_with(check, Duration::from_millis(1)).is_err());
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_decision_that_changes_while_the_load_runs_raises_the_stop_flag() {
        // Admitted at the first ask, withdrawn at the third.
        let (check, asked) = counting(3);
        let admission = admit_with(check, Duration::from_millis(5)).unwrap();
        assert!(!admission.stopped());
        let started = Instant::now();
        while !admission.stopped() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(admission.stopped(), "the generator must be told to stop");
        assert!(asked.load(Ordering::SeqCst) >= 3);
    }

    #[test]
    fn a_standing_admission_keeps_asking_only_while_the_generator_holds_it() {
        let (check, asked) = counting(u32::MAX);
        let admission = admit_with(check, Duration::from_millis(5)).unwrap();
        std::thread::sleep(Duration::from_millis(60));
        assert!(asked.load(Ordering::SeqCst) > 2 && !admission.stopped());
        drop(admission);
        std::thread::sleep(Duration::from_millis(40));
        let after_drop = asked.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(
            asked.load(Ordering::SeqCst),
            after_drop,
            "no asking after the generator is done"
        );
    }
}
