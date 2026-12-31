//! The VM probe check, run on fixture logs: no guest is booted and no load is generated.

use std::{fs, path::Path, process::Command};

const SESSION_LINE: &str = "[INFO  stutter::session::targeting] monitor_session_config \
                            source=monitor_config hwmon=false cpu_freq=true foreground_window=false\n";
const POINTER_WARNINGS: &str = "[WARN  stutter::ebpf::tracepoint_format] tracepoint_field_missing \
    path=/sys/kernel/tracing/events/block/block_rq_issue/format field=rq read_type=u64 request pointer\n\
    [WARN  stutter::ebpf::load] Block I/O correlation is approximate: using dev+sector hashing.\n";

/// The line that names the recording: a task it summarised, and why it stopped.
const END_LINES: &str = "[INFO  stutter::metrics::output] session task=424 comm=bash samples=847\n\
    [INFO  stutter::session] exiting stop_reason=max_duration_reached\n";

fn session(stat_waits: u64, kms_requested: bool) -> String {
    format!(
        r#"{{"config":{{"stat_wait":true,"faults":true,"block_io":true,"kms_timing":{kms_requested},
        "drm_fence_latency":true,"irq_latency":true}},"stop_reason":"max_duration_reached",
        "tasks":[{{"task":424,"stat_wait_count":{stat_waits},"sched_policy":"SCHED_NORMAL",
        "latency":{{"samples":6}}}}],
        "cpu_freq_sample_count":0,"block_io_event_count":3,"kms_flip_event_count":0,
        "drm_fence_event_count":0,"irq_event_count":0}}"#
    )
}

/// Whether the check accepts the two files, and what it printed.
fn check(name: &str, log: &str, session: &str) -> (bool, String) {
    let directory =
        std::env::temp_dir().join(format!("stutter-vm-probes-{name}-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let log = if log.is_empty() {
        String::new()
    } else {
        format!("{log}{END_LINES}")
    };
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

/// E-07: a wakeup of a task already on a CPU makes a latency sample that no stat-wait matches.
#[test]
fn more_latency_samples_than_stat_waits_fails_the_run() {
    for (name, from, to) in [
        ("excess", r#""samples":6"#, r#""samples":9"#),
        ("no-samples", r#""samples":6"#, r#""other":6"#),
        ("no-fair-task", "SCHED_NORMAL", "SCHED_FIFO"),
    ] {
        let good = session(7, true);
        assert!(good.contains(from), "{name}");
        let (passed, output) = check(name, SESSION_LINE, &good.replace(from, to));
        assert!(!passed, "{name}: {output}");
        assert!(output.contains("runnable-latency"), "{name}: {output}");
    }
}

/// Audit 51, A51-08: a count the check cannot read, or files of two recordings, are not evidence.
#[test]
fn missing_malformed_and_foreign_evidence_fails_the_run() {
    let good = session(7, true);
    let kms = r#""kms_flip_event_count":0"#;
    for (name, from, to) in [
        ("negative", kms, r#""kms_flip_event_count":-1"#),
        ("text", kms, r#""kms_flip_event_count":"unknown""#),
        ("fraction", kms, r#""kms_flip_event_count":1.5"#),
        ("absent", kms, r#""other":0"#),
        (
            "waits-text",
            r#""stat_wait_count":7"#,
            r#""stat_wait_count":"7""#,
        ),
        (
            "waits-absent",
            r#""stat_wait_count":7"#,
            r#""other_count":7"#,
        ),
        ("other-stop", "max_duration_reached", "interrupted"),
        ("other-task", r#""task":424"#, r#""task":425"#),
    ] {
        assert!(good.contains(from), "{name}");
        let (passed, output) = check(name, SESSION_LINE, &good.replace(from, to));
        assert!(!passed, "{name}: {output}");
    }
}
