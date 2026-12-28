use super::*;

fn input(event: Event, transaction: &str) -> Input<'_> {
    Input {
        event,
        transaction,
        boot_id: "b",
        action_id: "cpu-affinity-profile:game",
        operation: "CpuAffinityProfile".into(),
        process: Some((4242, 9)),
        success: true,
        affected_tasks: None,
        request: None,
        response: None,
        request_sha256: None,
        response_sha256: None,
        refusal_code: None,
    }
}

fn lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Every record chains to the one before it by the hash of its own body, from the genesis value.
fn chain_is_intact(records: &[Value]) -> bool {
    let mut prev = GENESIS.to_owned();
    records.iter().enumerate().all(|(index, record)| {
        let mut body = record.clone();
        let hash = body.as_object_mut().unwrap().remove("hash").unwrap();
        let intact = record["prev"] == prev
            && record["seq"] == (index as u64 + 1)
            && hash == record_hash(&body);
        prev = hash.as_str().unwrap().to_owned();
        intact
    })
}

#[test]
fn a_transactions_lifecycle_is_exported_as_one_hash_chain_naming_the_exact_transaction_and_process()
{
    let dir = tempfile::tempdir().unwrap();
    let export = ResearchExport::in_dir(dir.path());
    for event in [Event::Prepared, Event::Applied, Event::Restored] {
        export.record(input(event, &"ab".repeat(32)));
    }
    let records = lines(&dir.path().join(FILE));
    assert_eq!(records.len(), 3);
    assert!(chain_is_intact(&records));
    assert_eq!(
        records
            .iter()
            .map(|r| r["event"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["prepared", "applied", "restored"]
    );
    assert!(records.iter().all(|r| r["transaction"] == "ab".repeat(32)));
    assert_eq!(
        records[0]["process"],
        json!({ "pid": 4242, "start_ticks": 9 })
    );
    // Nobody but the worker may write it; who else may read it is the reader's grant, tested below.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(dir.path().join(FILE))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o077, 0, "private without a reader");
}

#[test]
fn a_worker_refusal_keeps_the_exact_request_and_response_inside_its_hash_chain() {
    let dir = tempfile::tempdir().unwrap();
    let request = serde_json::json!({ "request": "apply_prepared", "plan": { "descriptor": { "action_id": "cpu-affinity-profile:game" } } });
    let response = serde_json::json!({ "status": "error", "reason_code": "candidate_plan_descriptor_mismatch" });
    let request_sha256 = stutter_core::hash::sha256_hex(&serde_json::to_vec(&request).unwrap());
    let response_sha256 = stutter_core::hash::sha256_hex(&serde_json::to_vec(&response).unwrap());
    let transaction = request_sha256.clone();
    ResearchExport::in_dir(dir.path()).record(Input {
        event: Event::RequestRefused,
        transaction: &transaction,
        boot_id: "b",
        action_id: "cpu-affinity-profile:game",
        operation: "CpuAffinityProfile".into(),
        process: Some((4242, 9)),
        success: false,
        affected_tasks: None,
        request: Some(request.clone()),
        response: Some(response.clone()),
        request_sha256: Some(request_sha256.clone()),
        response_sha256: Some(response_sha256.clone()),
        refusal_code: Some("candidate_plan_descriptor_mismatch".into()),
    });
    let records = lines(&dir.path().join(FILE));
    assert!(chain_is_intact(&records));
    assert_eq!(records[0]["event"], "request_refused");
    assert_eq!(records[0]["transaction"], request_sha256);
    assert_eq!(records[0]["request"], request);
    assert_eq!(records[0]["response"], response);
    assert_eq!(records[0]["response_sha256"], response_sha256);
    assert_eq!(records[0]["success"], false);
}

#[test]
fn an_altered_or_dropped_record_breaks_the_chain() {
    let dir = tempfile::tempdir().unwrap();
    let export = ResearchExport::in_dir(dir.path());
    for event in [Event::Prepared, Event::Applied, Event::Restored] {
        export.record(input(event, "t1"));
    }
    let intact = lines(&dir.path().join(FILE));
    assert!(chain_is_intact(&intact));
    // A record changed in place.
    let mut altered = intact.clone();
    altered[1]["success"] = json!(false);
    assert!(!chain_is_intact(&altered));
    // A record removed from the middle.
    let mut dropped = intact.clone();
    dropped.remove(1);
    assert!(!chain_is_intact(&dropped));
    // Two records swapped.
    let mut swapped = intact;
    swapped.swap(1, 2);
    assert!(!chain_is_intact(&swapped));
}

#[test]
fn a_restarted_worker_continues_the_chain_and_a_torn_file_says_it_restarted() {
    let dir = tempfile::tempdir().unwrap();
    ResearchExport::in_dir(dir.path()).record(input(Event::Prepared, "t1"));
    // A new worker process picks the chain up where it ended.
    ResearchExport::in_dir(dir.path()).record(input(Event::Applied, "t1"));
    let records = lines(&dir.path().join(FILE));
    assert!(chain_is_intact(&records));
    // A last line that is not a record is never continued silently.
    let path = dir.path().join(FILE);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"seq\":3,\"ha")
        .unwrap();
    ResearchExport::in_dir(dir.path()).record(input(Event::Restored, "t1"));
    let text = std::fs::read_to_string(&path).unwrap();
    let last: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    assert_eq!(last["chain_restarted"], true);
    assert_eq!(last["prev"], GENESIS);
}

#[test]
fn a_failed_write_never_fails_the_worker_and_the_gap_is_carried_on_the_next_record() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gone");
    let export = ResearchExport::in_dir(&path);
    // The runtime directory does not exist: the write fails, silently for the caller.
    export.record(input(Event::Prepared, "t1"));
    export.record(input(Event::Applied, "t1"));
    std::fs::create_dir(&path).unwrap();
    export.record(input(Event::Restored, "t1"));
    let records = lines(&path.join(FILE));
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["dropped_before"], 2);
    // And a worker with no export directory records nothing at all.
    ResearchExport::disabled().record(input(Event::Prepared, "t1"));
}

/// The export stays bounded: past the limit the file is rotated, one previous file is kept, and the chain runs through
/// both, also when the worker restarts between the rotation and the next write.
#[test]
fn the_export_rotates_and_the_chain_continues_across_files_and_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    let export = ResearchExport::in_dir(dir.path()).rotating_at(1_000);
    for _ in 0..3 {
        export.record(input(Event::Prepared, "t1"));
    }
    let both = || {
        let mut records = lines(&previous_of(&path));
        records.extend(lines(&path));
        records
    };
    assert!(previous_of(&path).exists());
    let records = both();
    assert!(records.windows(2).all(|pair| {
        pair[1]["prev"] == pair[0]["hash"]
            && pair[1]["seq"].as_u64() == pair[0]["seq"].as_u64().map(|seq| seq + 1)
    }));
    assert_eq!(records.last().unwrap()["seq"], 3);
    // A restart with only the rotated file left continues from it.
    std::fs::rename(&path, previous_of(&path)).unwrap();
    ResearchExport::in_dir(dir.path()).record(input(Event::Applied, "t1"));
    let records = both();
    assert_eq!(records.last().unwrap()["seq"], 4);
    assert_eq!(
        records.last().unwrap()["prev"],
        records[records.len() - 2]["hash"]
    );
    // Many records never leave more than the two files, each near the bound.
    let export = ResearchExport::in_dir(dir.path()).rotating_at(1_000);
    for _ in 0..50 {
        export.record(input(Event::Prepared, "t2"));
    }
    assert!(std::fs::metadata(&path).unwrap().len() <= 1_000);
    assert!(std::fs::metadata(previous_of(&path)).unwrap().len() <= 1_000);
}

#[test]
fn a_rotation_that_fails_drops_the_record_instead_of_passing_the_bound_and_says_so_later() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    let export = ResearchExport::in_dir(dir.path()).rotating_at(600);
    export.record(input(Event::Prepared, "a"));
    let kept = std::fs::metadata(&path).unwrap().len();
    // The previous file's name is taken by a directory that is not empty: the rename cannot happen.
    std::fs::create_dir_all(previous_of(&path).join("occupied")).unwrap();
    for _ in 0..8 {
        export.record(input(Event::Applied, "a"));
    }
    assert!(std::fs::metadata(&path).unwrap().len() <= 600.max(kept));
    std::fs::remove_dir_all(previous_of(&path)).unwrap();
    export.record(input(Event::Restored, "a"));
    let last = lines(&path).pop().unwrap();
    assert!(last["dropped_before"].as_u64().unwrap() > 0);
}

#[test]
fn the_export_is_private_to_the_worker_and_readable_only_by_the_named_user() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    // Without a reader nobody else can read it at all.
    ResearchExport::in_dir(dir.path()).record(input(Event::Prepared, "t1"));
    assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o077, 0);
    ResearchExport::in_dir(dir.path())
        .readable_by(4_242)
        .record(input(Event::Applied, "t1"));
    let file = std::fs::File::open(&path).unwrap();
    assert!(crate::syscall::grants_read_only_to(&file, 4_242));
    assert!(!crate::syscall::grants_read_only_to(&file, 4_243));
    // Others get nothing; the group bits shown are the ACL's mask for the named user.
    assert_eq!(file.metadata().unwrap().mode() & 0o007, 0);
}

#[test]
fn an_applied_record_says_how_many_tasks_it_reached_and_others_say_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let export = ResearchExport::in_dir(dir.path());
    export.record(input(Event::Prepared, "t1"));
    export.record(Input {
        affected_tasks: Some(3),
        ..input(Event::Applied, "t1")
    });
    let records = lines(&dir.path().join(FILE));
    assert!(chain_is_intact(&records));
    assert!(records[0].get("affected_tasks").is_none());
    assert_eq!(records[1]["affected_tasks"], 3);
}
