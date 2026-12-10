//! The live log tail a monitor session uses: bounded lines, frames held back rather than dropped when the session is
//! busy, rejected rows counted, and no mixing of a replaced or truncated log with the one it started on.

use std::os::unix::fs::MetadataExt;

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
                LineOutcome::Rejected | LineOutcome::NoTimestamp => rejected += 1,
                LineOutcome::NotData => {}
            }
        }
        if pending.len() > MAX_LINE_BYTES {
            oversize += u64::from(!discarding);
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
