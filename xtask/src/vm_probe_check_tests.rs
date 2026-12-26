//! The VM probe check, run on fixture logs: no guest is booted and no load is generated.

use std::{fs, path::Path, process::Command};

const SESSION_LINE: &str = "[INFO  stutter::session::targeting] monitor_session_config \
                            source=monitor_config hwmon=false cpu_freq=true foreground_window=false\n";
const POINTER_WARNINGS: &str = "[WARN  stutter::ebpf::tracepoint_format] tracepoint_field_missing \
    path=/sys/kernel/tracing/events/block/block_rq_issue/format field=rq read_type=u64 request pointer\n\
    [WARN  stutter::ebpf::load] Block I/O correlation is approximate: using dev+sector hashing.\n";

fn session(stat_waits: u64, kms_requested: bool) -> String {
    format!(
        r#"{{"config":{{"stat_wait":true,"faults":true,"block_io":true,"kms_timing":{kms_requested},
        "drm_fence_latency":true,"irq_latency":true}},"tasks":[{{"stat_wait_count":{stat_waits}}}],
        "cpu_freq_sample_count":0,"block_io_event_count":3,"kms_flip_event_count":0,
        "drm_fence_event_count":0,"irq_event_count":0}}"#
    )
}

/// Whether the check accepts the two files, and what it printed.
fn check(name: &str, log: &str, session: &str) -> (bool, String) {
    let directory =
        std::env::temp_dir().join(format!("stutter-vm-probes-{name}-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("log"), log).unwrap();
    fs::write(directory.join("session.json"), session).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/smoke/check_vm_probes.sh");
    let output = Command::new("bash")
        .arg(script)
        .arg(directory.join("log"))
        .arg(directory.join("session.json"))
        .output()
        .unwrap();
    fs::remove_dir_all(&directory).unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr),
    )
}

#[test]
fn a_clean_run_reports_which_probes_emitted_nothing() {
    let log = format!("{SESSION_LINE}{POINTER_WARNINGS}");
    let (passed, output) = check("clean", &log, &session(7, true));

    assert!(passed, "{output}");
    assert!(output.contains("stat-wait\tyes\t7\n"), "{output}");
    assert!(output.contains("block-io\tyes\t3\n"), "{output}");
    assert!(
        output.contains("kms-timing\tyes\tno: not exercised"),
        "{output}"
    );
}

#[test]
fn a_warning_the_check_does_not_name_fails_the_run() {
    for (name, line) in [
        (
            "kms",
            "[WARN  stutter::ebpf::preflight] KMS timing tracepoints missing; continuing without\n",
        ),
        (
            "activation",
            "[WARN  stutter::ebpf::load] probe_activation_warning key=BlockIo message=x\n",
        ),
        (
            "attach",
            "[WARN  stutter::ebpf::attach] optional_probe_attach_failed key=CpuFreq\n",
        ),
        ("error", "[ERROR stutter::session] anything\n"),
        (
            "other-field",
            "[WARN  stutter::ebpf::tracepoint_format] tracepoint_field_missing \
             path=/sys/kernel/tracing/events/block/block_rq_issue/format field=sector read_type=u64\n",
        ),
    ] {
        let log = format!("{SESSION_LINE}{POINTER_WARNINGS}{line}");
        let (passed, output) = check(name, &log, &session(7, true));
        assert!(!passed, "{name}: {output}");
    }
}

#[test]
fn a_run_that_shows_too_little_fails() {
    for (name, log, session) in [
        ("empty-log", String::new(), session(7, true)),
        ("no-stat-wait", SESSION_LINE.to_owned(), session(0, true)),
        ("not-requested", SESSION_LINE.to_owned(), session(7, false)),
        (
            "no-cpu-freq",
            SESSION_LINE.replace("cpu_freq=true", "cpu_freq=false"),
            session(7, true),
        ),
    ] {
        let (passed, output) = check(name, &log, &session);
        assert!(!passed, "{name}: {output}");
    }
}
