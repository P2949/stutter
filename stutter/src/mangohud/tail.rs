//! The live log tail a monitor session uses: bounded lines, frames held back rather than dropped when the session is
//! busy, rejected rows counted, and no mixing of a replaced or truncated log with the one it started on.

use std::{
    os::unix::fs::MetadataExt,
    sync::atomic::{AtomicU64, Ordering},
};

use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};

use super::{
    guarded::{MAX_LINE_BYTES, open_log},
    parser::{LineOutcome, MangoHudLiveParser},
    schema::detect_layout,
    *,
};
use crate::recorder::FrameEvent;

pub async fn tail_frames(
    path: std::path::PathBuf,
    start_offset: u64,
    tx: tokio::sync::mpsc::Sender<FrameEvent>,
    idle_sleep: Duration,
    lost: &AtomicU64,
) -> anyhow::Result<()> {
    let opened = open_log(&path).with_context(|| {
        format!(
            "failed to open MangoHud log for tailing: {}",
            path.display()
        )
    })?;
    let identity = opened.metadata()?;
    let mut file = tokio::fs::File::from_std(opened);
    file.seek(SeekFrom::Start(start_offset)).await?;
    let mut offset = start_offset;

    let mut read_buf = vec![0_u8; 8192];
    let mut pending = Vec::new();
    let mut discarding = false;
    let (mut oversize, mut rejected, mut reported) = (0_u64, 0_u64, 0_u64);
    let layout = detect_layout(&path)?;
    log::info!(
        "mangohud_schema_detected path={} frametime_idx={} elapsed_idx={:?} elapsed_unit={:?} data_start_offset={}",
        path.display(),
        layout.schema.frametime_idx,
        layout.schema.elapsed_idx,
        layout.schema.elapsed_unit,
        layout.data_start_offset
    );
    let mut parser = MangoHudLiveParser::new(layout.schema);

    loop {
        let n = file
            .read(&mut read_buf)
            .await
            .with_context(|| format!("failed to read MangoHud log {}", path.display()))?;
        if n == 0 {
            let now = std::fs::symlink_metadata(&path)?;
            anyhow::ensure!(
                now.dev() == identity.dev() && now.ino() == identity.ino() && now.len() >= offset,
                "the MangoHud log was replaced or truncated while it was tailed: {}",
                path.display()
            );
            if tx.is_closed() {
                return Ok(());
            }
            tokio::time::sleep(idle_sleep).await;
            continue;
        }
        offset = offset.saturating_add(n as u64);
        pending.extend_from_slice(&read_buf[..n]);

        while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
            let raw: Vec<u8> = pending.drain(..=newline).collect();
            if std::mem::take(&mut discarding) {
                continue;
            }
            if raw.len() > MAX_LINE_BYTES {
                lost.fetch_add(1, Ordering::Relaxed);
                oversize += 1;
                continue;
            }
            match parser.parse_line_checked(&String::from_utf8_lossy(&raw)) {
                LineOutcome::Frame(frame) => {
                    // A full channel holds the log back; nothing is thrown away.
                    if tx.send(frame).await.is_err() {
                        return Ok(());
                    }
                }
                LineOutcome::Rejected | LineOutcome::NoTimestamp => {
                    rejected += 1;
                    lost.fetch_add(1, Ordering::Relaxed);
                }
                LineOutcome::NotData => {}
            }
        }
        if pending.len() > MAX_LINE_BYTES {
            oversize += u64::from(!discarding);
            lost.fetch_add(u64::from(!discarding), Ordering::Relaxed);
            discarding = true;
            pending.clear();
        }
        if oversize + rejected > reported {
            reported = oversize + rejected;
            log::warn!(
                "mangohud_tail_lines_lost path={} rejected={rejected} oversize={oversize}",
                path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rows_the_tail_cannot_read_are_counted_as_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.csv");
        std::fs::write(&path, "fps,frametime,elapsed\n").unwrap();
        let start = std::fs::metadata(&path).unwrap().len();
        let long = "9".repeat(MAX_LINE_BYTES + 1);
        std::fs::write(
            &path,
            format!("fps,frametime,elapsed\n50,20.0,1000000\n50,broken,2000000\n{long}\n50,20.0,3000000\n"),
        )
        .unwrap();
        // One slot, read late: parser rejects happen while the consumer is full, and a full channel loses nothing.
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let lost = std::sync::Arc::new(AtomicU64::new(0));
        let tail = tokio::spawn({
            let lost = lost.clone();
            async move { tail_frames(path, start, tx, Duration::from_millis(1), &lost).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;

        for _ in 0..2 {
            assert_eq!(rx.recv().await.unwrap().frametime_ms, 20.0);
        }
        assert_eq!(lost.load(Ordering::Relaxed), 2);
        drop(rx);
        tail.await.unwrap().unwrap();
    }
}
