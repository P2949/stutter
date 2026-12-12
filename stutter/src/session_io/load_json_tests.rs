use std::ffi::CString;

use super::*;
use crate::recorder::FrameEvent;

fn dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("stutter-loadjson-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_fifo_is_refused_without_blocking() {
    let dir = dir("fifo");
    let fifo = dir.join("frames.ndjson");
    let c = CString::new(fifo.to_str().unwrap()).unwrap();
    // SAFETY: `c` is a valid NUL-terminated path that outlives the call; mkfifo only reads it.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let error = count_ndjson_file::<FrameEvent>(&fifo).unwrap_err();
    assert!(
        format!("{error:#}").contains("not a regular file"),
        "{error:#}"
    );
    assert!(load_json_file::<serde_json::Value>(&fifo).is_err());
    assert!(load_ndjson_file_filtered::<FrameEvent, _>(&fifo, |_| true).is_err());
}

#[test]
fn a_directory_and_a_missing_path_are_refused() {
    let dir = dir("dir");
    assert!(load_json_file::<serde_json::Value>(&dir).is_err());
    assert!(load_json_file::<serde_json::Value>(&dir.join("absent.json")).is_err());
}

#[test]
fn an_oversized_file_is_refused_by_size_before_reading() {
    let dir = dir("big");
    let path = dir.join("sparse.json");
    let file = fs::File::create(&path).unwrap();
    file.set_len(MAX_JSON_BYTES + 1).unwrap();
    let error = load_json_file::<serde_json::Value>(&path).unwrap_err();
    assert!(format!("{error:#}").contains("report bound"), "{error:#}");
}

#[test]
fn ordinary_and_malformed_ndjson_behave() {
    let dir = dir("ndjson");
    let path = dir.join("frames.ndjson");
    fs::write(
        &path,
        "{\"elapsed_ms\":0,\"frametime_ms\":16.7}\n{\"elapsed_ms\":16,\"frametime_ms\":16.7}\n",
    )
    .unwrap();
    assert_eq!(count_ndjson_file::<FrameEvent>(&path).unwrap(), 2);
    assert_eq!(
        load_ndjson_file_filtered::<FrameEvent, _>(&path, |e| e.elapsed_ms > 0)
            .unwrap()
            .len(),
        1
    );
    fs::write(
        &path,
        "{\"elapsed_ms\":0,\"frametime_ms\":16.7}\n{not json}\n",
    )
    .unwrap();
    assert!(count_ndjson_file::<FrameEvent>(&path).is_err());
    fs::write(&path, "").unwrap();
    assert_eq!(count_ndjson_file::<FrameEvent>(&path).unwrap(), 0);
}

#[test]
#[ignore = "benchmark"]
fn bench_report_load_large_ndjson() {
    let path = std::env::temp_dir().join("large_bench.ndjson");
    let mut data = String::with_capacity(100_000 * 50);
    for i in 0..100_000 {
        data.push_str(&format!(
            r#"{{"elapsed_ms":{},"frametime_ms":16.7}}"#,
            i * 16
        ));
        data.push('\n');
    }
    std::fs::write(&path, data).unwrap();
    let events = load_ndjson_file_filtered::<FrameEvent, _>(&path, |_| true).unwrap();
    assert_eq!(events.len(), 100_000);
    std::fs::remove_file(path).ok();
}
