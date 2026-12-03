//! The raw fault record a campaign writes beside a study, in the form the matrix verifier reads. Written by the probes
//! that inject a benign fault and by the driver when it observes one it handled itself.

use std::fs::File;

use serde_json::{Value, json};

use crate::autotune::research::report_store::write_new;

pub const LAUNCH_CANCELLATION_FILE: &str = "fault-probe-launch-cancellation.json";
/// The campaign's own idle process cancelled and settled: supporting evidence of the cancellation path, under its own class
/// and file. It is never the cancellation of a launched game, and it must not occupy that class's immutable record.
pub const OWNED_IDLE_CANCELLATION_FILE: &str = "fault-probe-owned-idle-cancellation.json";
pub const FOCUS_INTERRUPTION_FILE: &str = "fault-probe-focus-interruption.json";
pub const UNRESOLVED_OWNERSHIP_FILE: &str = "fault-probe-unresolved-ownership.json";
/// How long a cancelled launch may take to be proven settled.
pub const CANCEL_BOUND_SECONDS: u64 = 150;

pub fn put(dir: &File, name: &str, class: &str, passed: bool, detail: Value) {
    let Some(binary) = crate::autotune::research::deploy_receipt::own_binary_sha256() else {
        return;
    };
    let record = json!({
        "class": class, "mode": "physical",
        "outcome": if passed { "passed" } else { "failed" },
        "binary_sha256": binary, "detail": detail,
    });
    let written = serde_json::to_vec_pretty(&record)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| write_new(dir, name, &bytes));
    if let Err(error) = written {
        log::debug!("fault record {class} not recorded: {error:#}");
    }
}
