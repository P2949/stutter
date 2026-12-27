//! The VM probe checker reads two files of one recording and passes only on counts it can read (Audit 51, A51-08).

use std::{fs, process::Command};

use serde_json::{Value, json};

const LOG: &str = "[INFO  stutter] monitor_session_config source=monitor_config cpu_freq=true \n\
[INFO  stutter::metrics::output] session task=424 comm=bash samples=847\n\
[INFO  stutter] exiting stop_reason=max_duration_reached\n";

fn session() -> Value {
    json!({
        "stop_reason": "max_duration_reached",
        "config": {"stat_wait": true, "faults": true, "block_io": true, "kms_timing": true,
                   "drm_fence_latency": true, "irq_latency": true},
        "tasks": [{"task": 424, "stat_wait_count": 12}],
        "cpu_freq_sample_count": 3,
        "block_io_event_count": 0,
        "kms_flip_event_count": 0,
        "drm_fence_event_count": 0,
        "irq_event_count": 5,
    })
}

fn passes(log: &str, session: &Value) -> bool {
    let directory = tempfile::tempdir().unwrap();
    let (log_path, session_path) = (
        directory.path().join("all.log"),
        directory.path().join("session.json"),
    );
    fs::write(&log_path, log).unwrap();
    fs::write(&session_path, session.to_string()).unwrap();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../scripts/smoke/check_vm_probes.sh");
    Command::new("bash")
        .args([script, log_path, session_path])
        .output()
        .unwrap()
        .status
        .success()
}

#[test]
fn missing_malformed_and_foreign_evidence_fails_the_check() {
    assert!(passes(LOG, &session()));
    let with = |pointer: &str, value: Value| {
        let mut changed = session();
        *changed.pointer_mut(pointer).unwrap() = value;
        passes(LOG, &changed)
    };
    for value in [json!(-1), json!("unknown"), json!(1.5), Value::Null] {
        assert!(!with("/kms_flip_event_count", value.clone()), "{value}");
        assert!(!with("/tasks/0/stat_wait_count", value.clone()), "{value}");
    }
    assert!(!with("/tasks/0/stat_wait_count", json!(0)));
    assert!(!with("/tasks", json!([])));
    let mut uncounted = session();
    uncounted
        .as_object_mut()
        .unwrap()
        .remove("kms_flip_event_count");
    assert!(!passes(LOG, &uncounted));
    // A log of another recording: another stop, or a task this session does not hold.
    assert!(!with("/stop_reason", json!("interrupted")));
    assert!(!with("/tasks/0/task", json!(425)));
    assert!(!passes("", &session()));
}
