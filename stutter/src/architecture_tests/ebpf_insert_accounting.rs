//! A map insert that fails loses an observation, so each one is counted (PLAN BP-08/E-09), and nothing is tolerated
//! as lost by default (PLAN E-01).

use std::fs;

#[test]
fn every_map_insert_in_the_kernel_programs_accounts_for_its_failure() {
    let sources = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("stutter-ebpf/src");
    let mut checked = 0;
    for entry in fs::read_dir(&sources).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "rs") {
            continue;
        }
        let content = fs::read_to_string(&path).unwrap();
        for (at, _) in content.match_indices(".insert(") {
            let rest = &content[at..];
            let failure = rest
                .find(".is_err()")
                .filter(|end| !rest[..*end].contains(';'))
                .unwrap_or_else(|| {
                    panic!("{}: an insert whose failure is not tested", path.display())
                });
            let handled = rest[failure..].lines().skip(1).take(2).any(|line| {
                line.contains("increment_drop_counter(") || line.trim_start().starts_with("return ")
            });
            assert!(
                handled,
                "{}: an insert failure that is neither counted nor returned",
                path.display()
            );
            checked += 1;
        }
    }
    assert!(
        checked >= 14,
        "only {checked} inserts found; the scan no longer sees the programs"
    );

    // The failures handed back to the caller instead of counted on the spot are counted there.
    let scheduler = fs::read_to_string(sources.join("scheduler.rs")).unwrap();
    for failure in [
        "if !wakeup_data::next_wakeup_seq(pid, &mut seq) {",
        "WAKEUP_RECORD_INSERT_FAILED => {",
        "WAKEUP_CONSUME_CURSOR_INSERT_FAILED => {",
    ] {
        let after = &scheduler[scheduler.find(failure).expect(failure)..];
        assert!(
            after
                .lines()
                .skip(1)
                .take(1)
                .any(|line| line.contains("increment_drop_counter(DROP_WAKEUP_DATA_INSERT_FAILED)")),
            "{failure} is not counted"
        );
    }
    let queue = fs::read_to_string(sources.join("block_queue.rs")).unwrap();
    assert!(
        queue.contains("Queued::Failed => increment_drop_counter(DROP_BLOCK_START_INSERT_FAILED)")
    );
    // An ambiguous submitter is counted where it costs a measurement: at the issue that finds it.
    let io = fs::read_to_string(sources.join("block_io.rs")).unwrap();
    let refused = "if queuer == Some(AMBIGUOUS_QUEUER) {";
    let after = &io[io.find(refused).expect(refused)..];
    assert!(
        after.lines().skip(1).take(1).any(|line| {
            line.contains("increment_drop_counter(DROP_BLOCK_SUBMITTER_AMBIGUOUS)")
        })
    );
}

#[test]
fn no_loss_is_tolerated_by_default() {
    let policy = crate::autotune::quality::OnlineDataQualityPolicy::default();
    assert_eq!(policy.max_drop_counter_total, 0);
}
