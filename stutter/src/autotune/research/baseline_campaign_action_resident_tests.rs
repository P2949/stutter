//! The raw windows and the resident observation an action study's stand-in controller seals beside its planner
//! observation, derived as the production sealing derives it: the same collector over the raw counters.

use std::{os::unix::fs::PermissionsExt, path::Path};

use crate::autotune::research::{
    child_verify::AttemptProcess, evidence_producers, long_receipt::SessionProcess,
    resident_observation, resident_observer,
};

/// The cgroup the fixture's game stands in, written into the raw windows and the observation alike.
const CGROUP: &str = "/user.slice/fixture-game.scope";

/// Seal beside the study in `dir` what the runtime counted of each session in `history` (process, started, ended): the raw
/// windows the planner observation is checked against, and the resident observation derived from them, which the real
/// verifier must accept: every sample of each source counted, the renderer bound by the one named device, the owners
/// identified.
pub(super) fn seal(dir: &Path, history: &[(SessionProcess, u64, u64)]) {
    let mut raw = Vec::new();
    let mut entries = Vec::new();
    let mut processes = Vec::new();
    for (slot, &(process, started, ended)) in history.iter().enumerate() {
        let mut window = super::latency_fixtures::raw_planner_window(
            (process.pid, process.start_ticks, process.uid),
            slot as u32,
            started + 10,
            ended - 10,
        );
        window["cgroup"] = serde_json::json!(CGROUP);
        raw.push(window);
        let attempt = AttemptProcess {
            slot: slot as u32,
            pid: process.pid,
            start_ticks: process.start_ticks,
            uid: process.uid,
            started_unix: started,
            completed_unix: ended,
        };
        let mut collector =
            evidence_producers::ResidentCollector::new(attempt.clone(), started + 10);
        collector.renderer_bound(true);
        collector.cgroup(CGROUP);
        collector.owners_identified(true);
        for _ in 0..600 {
            collector.cpu_sample();
            collector.gpu_sample();
            collector.psi_sample();
        }
        collector.lost_samples(0);
        collector.runnable(0, 0);
        entries.push(collector.finish(ended - 10));
        processes.push(attempt);
    }
    resident_observer::archive::rewrite_for_test(dir, resident_observer::WINDOWS_FILE, &raw);
    let bytes = evidence_producers::resident_observation_document(entries);
    resident_observation::verify(&bytes, &processes).unwrap();
    let sealed = dir.join(resident_observation::FILE);
    std::fs::write(&sealed, bytes).unwrap();
    std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o600)).unwrap();
}
