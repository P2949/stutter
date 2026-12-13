//! A45-06: the receipt and its raw evidence are read by the opened descriptor, bounded, never through a symlink or a FIFO.
use super::*;

#[test]
fn a_regular_file_is_read_and_everything_else_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("receipt.json");
    std::fs::write(&file, b"{}").unwrap();
    assert_eq!(read_regular_bounded(&file, 16), Ok(Some(b"{}".to_vec())));
    assert_eq!(read_regular_bounded(&dir.path().join("none"), 16), Ok(None));
    // Over the bound.
    std::fs::write(&file, vec![b'x'; 17]).unwrap();
    assert_eq!(
        read_regular_bounded(&file, 16),
        Err(BoundedRead::NotRegular)
    );
    // A symlink, even to a good file, is not read.
    let target = dir.path().join("target.json");
    std::fs::write(&target, b"{}").unwrap();
    let link = dir.path().join("link.json");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_eq!(
        read_regular_bounded(&link, 16),
        Err(BoundedRead::NotRegular)
    );
    // A directory is not a file.
    assert_eq!(
        read_regular_bounded(dir.path(), 16),
        Err(BoundedRead::NotRegular)
    );
    // A FIFO neither blocks nor reads.
    let fifo = dir.path().join("fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        read_regular_bounded(&fifo, 16),
        Err(BoundedRead::NotRegular)
    );
}
