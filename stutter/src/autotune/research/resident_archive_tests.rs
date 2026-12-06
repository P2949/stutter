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
