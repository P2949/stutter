use serde_json::json;

use super::*;

fn record(seq: u64, prev: &str) -> Value {
    json!({ "seq": seq, "prev": prev, "hash": format!("h{seq}"), "unix_nanos": "1" })
}

fn export(dir: &std::path::Path, records: &[Value]) -> std::path::PathBuf {
    let path = dir.join("research-transactions.jsonl");
    let lines: String = records.iter().map(|record| format!("{record}\n")).collect();
    std::fs::write(&path, lines).unwrap();
    path
}

#[test]
fn a_studys_copy_is_everything_from_its_start_cursor_to_its_end() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        current(&dir.path().join("absent.jsonl")),
        Ok(ExportCursor::genesis())
    );
    let path = export(dir.path(), &[record(1, GENESIS), record(2, "h1")]);
    let start = current(&path).unwrap();
    assert_eq!((start.seq, start.hash.as_str()), (2, "h2"));
    // Nothing written since: the copy is empty and ends where it began.
    assert_eq!(since(&path, &start), Ok((Vec::new(), start.clone())));

    let path = export(
        dir.path(),
        &[
            record(1, GENESIS),
            record(2, "h1"),
            record(3, "h2"),
            record(4, "h3"),
        ],
    );
    let (records, end) = since(&path, &start).unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(end.seq, 4);
    assert_eq!(check(&records, &start, Some(&end)), Ok(()));
    // A copy that lost its first or its last record no longer meets its cursors.
    assert_eq!(
        check(&records[1..], &start, Some(&end)),
        Err("WorkerTransactionsDoNotStartAtTheCursor")
    );
    assert_eq!(
        check(&records[..1], &start, Some(&end)),
        Err("WorkerTransactionsDoNotEndAtTheCursor")
    );
    assert_eq!(
        check(&[], &start, Some(&end)),
        Err("WorkerTransactionsDoNotEndAtTheCursor")
    );

    // An export that no longer reaches back to the cursor is refused.
    let path = export(dir.path(), &[record(4, "h3")]);
    assert_eq!(
        since(&path, &start),
        Err("WorkerTransactionsDoNotStartAtTheCursor")
    );
}

#[test]
fn a_replay_holds_the_copy_to_both_cursors() {
    let bytes = |value: &ExportCursor| serde_json::to_vec(value).unwrap();
    let start = bytes(&ExportCursor::genesis());
    let end = bytes(&ExportCursor {
        seq: 2,
        hash: "h2".to_owned(),
    });
    let copy = serde_json::to_vec(&[record(1, GENESIS), record(2, "h1")]).unwrap();
    let cut = serde_json::to_vec(&[record(1, GENESIS)]).unwrap();
    // With either cursor missing nothing shows the copy is whole.
    for (start, end) in [(None, None), (None, Some(&end)), (Some(&start), None)] {
        assert_eq!(
            replayed(start.map(Vec::as_slice), end.map(Vec::as_slice), &copy),
            Err("WorkerExportCursorMissing")
        );
    }
    assert_eq!(replayed(Some(&start), Some(&end), &copy), Ok(()));
    assert_eq!(
        replayed(Some(&start), Some(&end), &cut),
        Err("WorkerTransactionsDoNotEndAtTheCursor")
    );
    assert_eq!(
        replayed(Some(&start), Some(b"{}"), &copy),
        Err("WorkerExportCursorUnreadable")
    );
}
