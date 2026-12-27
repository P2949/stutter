use std::os::unix::fs::PermissionsExt;

use serde_json::json;

use super::*;

const NAME: &str = "resident-windows.json";

fn private_dir() -> (tempfile::TempDir, File) {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = File::from(crate::syscall::open_dir_no_symlinks(tmp.path()).unwrap());
    (tmp, dir)
}

/// Eight twenty-minute attempts with one epoch a second: the CP-LONG study volume.
fn long_study_rows() -> Vec<Value> {
    (0..8)
        .map(|attempt| {
            let epochs: Vec<Value> = (0..1_200)
                .map(|second| json!({ "unix": 1_000 + second, "events": 500, "max_ns": 700_000, "counts": vec![25u64; 24] }))
                .collect();
            json!({ "attempt": attempt, "epochs": epochs })
        })
        .collect()
}

#[test]
fn a_long_studys_evidence_round_trips_where_a_single_record_could_not_hold_it() {
    let (_tmp, dir) = private_dir();
    let uid = crate::syscall::geteuid();
    let rows = long_study_rows();
    assert!(serde_json::to_vec(&rows).unwrap().len() as u64 > MANIFEST_MAX);
    let files = encode(NAME, &rows).unwrap();
    assert_eq!(files.len(), 9);
    write(&dir, uid, &files).unwrap();
    assert_eq!(read(&dir, NAME, uid).unwrap().0, rows);
}

#[test]
fn an_interrupted_write_completes_on_retry_and_a_conflict_is_never_replaced() {
    let (_tmp, dir) = private_dir();
    let uid = crate::syscall::geteuid();
    let rows = long_study_rows();
    let files = encode(NAME, &rows).unwrap();
    // Interrupted after three chunks: no manifest, so there is no archive.
    write(&dir, uid, &files[..3]).unwrap();
    let absent = read(&dir, NAME, uid).unwrap_err();
    assert_eq!(
        absent
            .downcast_ref::<std::io::Error>()
            .map(std::io::Error::kind),
        Some(std::io::ErrorKind::NotFound)
    );
    write(&dir, uid, &files).unwrap();
    write(&dir, uid, &files).unwrap();
    assert_eq!(read(&dir, NAME, uid).unwrap().0, rows);
    let mut other = rows.clone();
    other[0]["attempt"] = 99.into();
    assert!(write(&dir, uid, &encode(NAME, &other).unwrap()).is_err());
    assert_eq!(read(&dir, NAME, uid).unwrap().0, rows);
}

#[test]
fn a_truncated_altered_or_missing_chunk_refuses_the_whole_archive() {
    let uid = crate::syscall::geteuid();
    let rows = long_study_rows();
    for damage in 0..3 {
        let (tmp, dir) = private_dir();
        write(&dir, uid, &encode(NAME, &rows).unwrap()).unwrap();
        let chunk = tmp.path().join("resident-windows.004.json");
        let bytes = std::fs::read(&chunk).unwrap();
        match damage {
            0 => std::fs::write(&chunk, &bytes[..bytes.len() / 2]).unwrap(),
            1 => {
                let mut altered = bytes.clone();
                let at = altered.len() / 2;
                altered[at] = altered[at].wrapping_add(1);
                std::fs::write(&chunk, altered).unwrap();
            }
            _ => std::fs::remove_file(&chunk).unwrap(),
        }
        let error = read(&dir, NAME, uid).unwrap_err();
        // A damaged archive must not read as an absent one.
        assert!(
            error.downcast_ref::<std::io::Error>().is_none(),
            "{damage}: {error:#}"
        );
    }
}

/// An attempt keeps at most `MAX_EVENTS` raw guard events and frames are what fill that bound (the GPU is sampled a
/// few times a second, not per frame): that many frame events with the longest values fit one chunk. A larger attempt is
/// refused when encoded, never cut.
#[test]
fn the_largest_frame_event_attempt_fits_one_chunk() {
    use crate::{
        autotune::research::resident_observer::guard_events::{GuardEvent, MAX_EVENTS},
        recorder::FrameEvent,
    };
    let events: Vec<GuardEvent> = (0..MAX_EVENTS as u64)
        .map(|_| GuardEvent::Frame {
            at: u64::MAX,
            origin: None,
            event: FrameEvent {
                elapsed_ms: u64::MAX,
                frametime_ms: 16.666_666_666_666_668,
            },
        })
        .collect();
    let row = serde_json::json!({ "attempt": 0, "events": events });
    assert_eq!(encode(NAME, std::slice::from_ref(&row)).unwrap().len(), 2);
    let oversize = Value::String("x".repeat(MAX_CHUNK_BYTES as usize));
    assert!(encode(NAME, &[oversize]).is_err());
}

#[test]
fn a_manifest_over_written_chunks_is_the_very_manifest_over_their_bytes_and_holds_none_of_them() {
    let rows: Vec<Vec<u8>> = vec![
        br#"{"a":1}"#.to_vec(),
        br#"{"b":2}"#.to_vec(),
        br#"{"c":3}"#.to_vec(),
    ];
    let whole = encode_chunks("m.json", rows.clone()).unwrap();
    let mixed = encode_rows(
        "m.json",
        vec![
            Row::Written {
                bytes: rows[0].len() as u64,
                sha256: stutter_core::hash::sha256_hex(&rows[0]),
            },
            Row::Held(rows[1].clone()),
            Row::Held(rows[2].clone()),
        ],
    )
    .unwrap();
    // The first chunk is not in the files to write; the manifest is the same bytes, so its digest and every chunk's stand.
    assert_eq!(mixed.len(), whole.len() - 1);
    assert!(mixed.iter().all(|(name, _)| name != "m.000.json"));
    assert_eq!(mixed.last(), whole.last());
    // A written chunk is held to the same bound.
    let huge = encode_rows(
        "m.json",
        vec![Row::Written {
            bytes: MAX_CHUNK_BYTES + 1,
            sha256: "0".repeat(64),
        }],
    );
    assert!(huge.is_err());
}

#[test]
fn an_archive_declaring_more_than_the_bound_is_refused_before_any_chunk_is_read() {
    let (tmp, dir) = private_dir();
    let uid = crate::syscall::geteuid();
    // Individually valid chunk sizes whose sum is over the bound; no chunk file exists at all.
    let chunks: Vec<Chunk> = (0..(MAX_ARCHIVE_BYTES / MAX_CHUNK_BYTES + 1) as usize)
        .map(|index| Chunk {
            file: chunk_name(NAME, index),
            bytes: MAX_CHUNK_BYTES,
            sha256: "0".repeat(64),
        })
        .collect();
    let manifest = serde_json::to_vec(&Manifest { schema: 2, chunks }).unwrap();
    write_new_bounded(&dir, NAME, &manifest, MANIFEST_MAX).unwrap();
    let error = read(&dir, NAME, uid).unwrap_err();
    assert!(format!("{error:#}").contains("archive bound"), "{error:#}");
    drop(tmp);
}

#[test]
fn a_duplicate_or_misnamed_manifest_entry_is_refused() {
    let (_tmp, dir) = private_dir();
    let uid = crate::syscall::geteuid();
    let chunk = |file: String| Chunk {
        file,
        bytes: 2,
        sha256: stutter_core::hash::sha256_hex(b"{}"),
    };
    let manifest = serde_json::to_vec(&Manifest {
        schema: 2,
        chunks: vec![chunk(chunk_name(NAME, 0)), chunk(chunk_name(NAME, 0))],
    })
    .unwrap();
    write_new_bounded(&dir, NAME, &manifest, MANIFEST_MAX).unwrap();
    assert!(read(&dir, NAME, uid).is_err());
}

#[test]
fn streaming_visits_one_verified_chunk_at_a_time_and_stops_on_damage() {
    let (tmp, dir) = private_dir();
    let uid = crate::syscall::geteuid();
    let rows = long_study_rows();
    write(&dir, uid, &encode(NAME, &rows).unwrap()).unwrap();
    let mut seen = 0;
    for_each_chunk(&dir, NAME, uid, MAX_ARCHIVE_BYTES, |position, row| {
        assert_eq!(row, rows[position]);
        seen += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(seen, rows.len());
    std::fs::remove_file(tmp.path().join("resident-windows.005.json")).unwrap();
    let mut visited = 0;
    assert!(
        for_each_chunk(&dir, NAME, uid, MAX_ARCHIVE_BYTES, |_, _| {
            visited += 1;
            Ok(())
        })
        .is_err()
    );
    assert_eq!(
        visited, 5,
        "chunks before the damage were verified, none after"
    );
    // Damage in the very last chunk is found too: nothing is accepted on the strength of those before it.
    write(&dir, uid, &encode(NAME, &rows).unwrap()).unwrap();
    let last = tmp
        .path()
        .join(format!("resident-windows.{:03}.json", rows.len() - 1));
    std::fs::write(last, b"{}").unwrap();
    let mut visited = 0;
    assert!(
        for_each_chunk(&dir, NAME, uid, MAX_ARCHIVE_BYTES, |_, _| {
            visited += 1;
            Ok(())
        })
        .is_err()
    );
    assert_eq!(visited, rows.len() - 1);
}

#[test]
fn an_archive_too_large_to_hold_whole_is_refused_by_read_but_can_be_walked() {
    let (_tmp, dir) = private_dir();
    let uid = crate::syscall::geteuid();
    // Declared sizes only: under the archive bound, over what `read` will materialize.
    let count = (MAX_MATERIALIZED_BYTES / MAX_CHUNK_BYTES + 1) as usize;
    let chunks: Vec<Chunk> = (0..count)
        .map(|index| Chunk {
            file: chunk_name(NAME, index),
            bytes: MAX_CHUNK_BYTES,
            sha256: "0".repeat(64),
        })
        .collect();
    let manifest = serde_json::to_vec(&Manifest { schema: 2, chunks }).unwrap();
    write_new_bounded(&dir, NAME, &manifest, MANIFEST_MAX).unwrap();
    let error = read(&dir, NAME, uid).unwrap_err();
    assert!(
        format!("{error:#}").contains("too large to hold"),
        "{error:#}"
    );
    // Walking it reads the first chunk, which does not exist: damage, not a bound refusal.
    let walked = for_each_chunk(&dir, NAME, uid, MAX_ARCHIVE_BYTES, |_, _| Ok(())).unwrap_err();
    assert!(
        format!("{walked:#}").contains("archive chunk"),
        "{walked:#}"
    );
}

/// A45-12: a predicate that selects nearly everything is refused at the retention bound instead of materializing the
/// archive; a selective one is unaffected.
#[test]
fn a_selection_beyond_the_retention_bound_is_refused_and_a_narrow_one_is_not() {
    let (_tmp, dir) = private_dir();
    let uid = crate::syscall::geteuid();
    let rows = long_study_rows();
    write(&dir, uid, &encode(NAME, &rows).unwrap()).unwrap();
    let one = read_where_within(
        &dir,
        NAME,
        uid,
        1 << 20,
        |row| row["attempt"] == 3,
        |row| row,
    )
    .unwrap();
    assert_eq!(one.as_array().map(Vec::len), Some(1));
    assert!(read_where_within(&dir, NAME, uid, 1 << 20, |_| true, |row| row).is_err());
    assert_eq!(
        read_where(&dir, NAME, uid, |_| true)
            .unwrap()
            .as_array()
            .map(Vec::len),
        Some(8)
    );
}

fn peak_rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|rest| rest.split_whitespace().next()?.parse().ok())
        .unwrap()
}

fn dense_chunk(seed: u64) -> serde_json::Value {
    let (mut items, mut size, mut n) = (Vec::new(), 0_usize, 0_u64);
    while size < MAX_CHUNK_BYTES as usize - 4096 {
        let item = json!({"t": seed * 1_000_000_000 + n, "c": n % 7, "p": n % 4096});
        size += item.to_string().len() + 1;
        items.push(item);
        n += 1;
    }
    serde_json::Value::Array(items)
}

/// A45-12 measurement, run by hand (`-- --ignored --nocapture`): the largest legal selection, four near-maximum chunks
/// of dense small objects (the worst case for decoded size), all selected, read in a fresh process so building the
/// fixture does not count. Prints the reader's own peak RSS. Ignored because it writes 128 MiB.
#[test]
#[ignore = "writes 128 MiB and measures peak RSS; run by hand"]
fn measure_peak_rss_of_a_selection_at_the_retention_bound() {
    let uid = crate::syscall::geteuid();
    if let Ok(path) = std::env::var("STUTTER_MEASURE_ARCHIVE") {
        let dir = std::fs::File::open(path).unwrap();
        let before = peak_rss_kib();
        let selected = read_where(&dir, NAME, uid, |_| true);
        println!(
            "MEASURED selection {}; peak RSS before {} MiB, after {} MiB",
            if selected.is_ok() {
                "kept"
            } else {
                "refused at the retention bound"
            },
            before / 1024,
            peak_rss_kib() / 1024
        );
        return;
    }
    let (tmp, dir) = private_dir();
    let rows: Vec<serde_json::Value> = (0..4).map(dense_chunk).collect();
    write(&dir, uid, &encode(NAME, &rows).unwrap()).unwrap();
    drop(rows);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--nocapture", "--exact"])
        .arg(format!(
            "{}::measure_peak_rss_of_a_selection_at_the_retention_bound",
            module_path!().split_once("::").map_or("", |(_, rest)| rest)
        ))
        .env("STUTTER_MEASURE_ARCHIVE", tmp.path())
        .output()
        .unwrap();
    for line in String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.starts_with("MEASURED"))
    {
        println!("{line}");
    }
    assert!(output.status.success());
}

/// A46-11: a field the reader never looks at does not spend the retention bound. Rows whose epochs alone exceed it are
/// readable once projected, while the same selection unprojected is still refused.
#[test]
fn projecting_away_a_field_keeps_a_legal_selection_inside_the_retention_bound() {
    let (_tmp, dir) = private_dir();
    let uid = crate::syscall::geteuid();
    let bulky = "x".repeat(300 * 1024);
    let rows: Vec<Value> = (0..8)
        .map(|attempt| serde_json::json!({"attempt": attempt, "cpu_samples": 600, "epochs": [bulky.clone()]}))
        .collect();
    write(&dir, uid, &encode(NAME, &rows).unwrap()).unwrap();
    // 8 x 300 KiB does not fit 1 MiB; without the epochs the totals do.
    assert!(read_where_within(&dir, NAME, uid, 1 << 20, |_| true, |row| row).is_err());
    let kept = read_where_within(&dir, NAME, uid, 1 << 20, |_| true, without_epochs).unwrap();
    let kept = kept.as_array().unwrap();
    assert_eq!(kept.len(), 8);
    assert!(
        kept.iter()
            .all(|row| row.get("epochs").is_none() && row["cpu_samples"] == 600)
    );
}

/// A46-11: the retention bound is exact: a selection whose retained size equals it is read, one byte over is refused, and
/// one huge nested row is refused by size rather than by walking its depth.
#[test]
fn the_retention_bound_is_exact_and_a_single_huge_row_is_refused() {
    let (_tmp, dir) = private_dir();
    let uid = crate::syscall::geteuid();
    let rows: Vec<Value> = (0..4)
        .map(|attempt| serde_json::json!({"attempt": attempt, "pad": "y".repeat(1_000)}))
        .collect();
    write(&dir, uid, &encode(NAME, &rows).unwrap()).unwrap();
    let total: u64 = rows.iter().map(|row| row.to_string().len() as u64).sum();
    assert!(read_where_within(&dir, NAME, uid, total, |_| true, |row| row).is_ok());
    assert!(read_where_within(&dir, NAME, uid, total - 1, |_| true, |row| row).is_err());

    // One row that alone exceeds the bound, deeply nested, is refused the same way.
    let mut nested = serde_json::json!({"attempt": 9, "pad": "z".repeat(10_000)});
    for _ in 0..32 {
        nested = serde_json::json!({"attempt": 9, "inner": nested});
    }
    let (_tmp_nested, nested_dir) = private_dir();
    write(&nested_dir, uid, &encode(NAME, &[nested]).unwrap()).unwrap();
    assert!(read_where_within(&nested_dir, NAME, uid, 4_096, |_| true, |row| row).is_err());
}

#[test]
fn an_indexed_row_is_the_one_row_of_its_attempt_and_is_still_checked_against_the_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let row = |attempt: u64, pid: u64, mark: u64| json!({"attempt": attempt, "pid": pid, "start_ticks": 9, "mark": mark});
    rewrite_for_test(
        dir.path(),
        "w.json",
        &[row(0, 10, 1), row(1, 11, 2), row(2, 12, 3), row(2, 12, 4)],
    );
    let file = File::from(crate::syscall::open_dir_no_symlinks(dir.path()).unwrap());
    let uid = crate::syscall::geteuid();
    let index = AttemptIndex::of(&file, "w.json", uid).unwrap();
    assert_eq!(index.row(&file, uid, 1, 11, 9).unwrap()["mark"], 2);
    assert_eq!(index.row(&file, uid, 2, 12, 9), None, "claimed twice");
    assert_eq!(index.row(&file, uid, 3, 13, 9), None, "absent");
    // A chunk changed after indexing is refused when read.
    let chunk = dir.path().join(chunk_name("w.json", 0));
    std::fs::write(chunk, b"{}").unwrap();
    assert_eq!(index.row(&file, uid, 0, 10, 9), None);
}

/// Whatever the writer admits, a reader accepts: the total the manifest validation allows is also the write bound.
#[test]
fn an_archive_whose_declared_total_no_reader_would_accept_is_refused_at_write() {
    let written = |count: usize| {
        (0..count)
            .map(|_| Row::Written {
                bytes: MAX_CHUNK_BYTES,
                sha256: "0".repeat(64),
            })
            .collect::<Vec<_>>()
    };
    let at_bound = usize::try_from(MAX_ARCHIVE_BYTES / MAX_CHUNK_BYTES).unwrap();
    assert!(encode_rows("m.json", written(at_bound)).is_ok());
    assert!(encode_rows("m.json", written(at_bound + 1)).is_err());
}
