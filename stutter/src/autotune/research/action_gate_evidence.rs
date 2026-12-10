//! The durable form of what the gate saw.

use stutter_core::ids::ExperimentId;

use super::{GateEvidence, KernelState};

impl GateEvidence {
    /// The action receipts as the durable JSON recorded beside the action study.
    pub fn receipts_json(&self) -> serde_json::Value {
        let state = |state: &KernelState| {
            serde_json::json!({
                "root_pid": state.root_pid,
                "cpus_allowed": state.cpus_allowed,
                "cgroup": state.cgroup,
                "tasks": state.tasks,
                "processes": state.processes,
                "identity": state.identity,
            })
        };
        serde_json::Value::Array(
            self.receipts
                .iter()
                .map(|receipt| {
                    serde_json::json!({
                        "transaction": receipt.transaction.as_ref().map(ExperimentId::as_str),
                        "action": format!("{:?}", receipt.action),
                        "pid": u32::from(receipt.target.pid),
                        "start_ticks": receipt.target.start_ticks,
                        "uid": receipt.target.uid,
                        "original": state(&receipt.original),
                        "applied": state(&receipt.applied),
                        "restored": state(&receipt.restored),
                        "permitted_unix": receipt.permitted_unix,
                        "applied_unix": receipt.applied_unix,
                        "settled_unix": receipt.settled_unix,
                        "applied_clock": receipt.applied_clock,
                        "settled_clock": receipt.settled_clock,
                        "measure_from_unix": receipt.measured.map(|window| window.0),
                        "measure_until_unix": receipt.measured.map(|window| window.1),
                        "measure_from_clock": receipt.measure_from_clock,
                        "measure_until_clock": receipt.measure_until_clock,
                        "controller_ended": receipt.ended.as_ref().map(|end| end.0.as_str()),
                        "controller_reason": receipt.ended.as_ref().map(|end| end.1.as_str()),
                        "controller_evidence": receipt.ended.as_ref().map(|end| &end.2),
                        "peak_tokens": receipt.peak_tokens,
                        // Threads the original listing had and the complete post-restore listing no longer has: the
                        // witnessed exits that make the live rule and the verifier agree.
                        "exited": receipt
                            .original
                            .tasks
                            .keys()
                            .filter(|tid| !receipt.restored.tasks.contains_key(tid))
                            .collect::<Vec<_>>(),
                        "exited_processes": receipt
                            .original
                            .processes
                            .keys()
                            .filter(|pid| !receipt.restored.processes.contains_key(pid))
                            .collect::<Vec<_>>(),
                    })
                })
                .collect(),
        )
    }
}
