//! Resident evidence written while its study still runs: each ended attempt's chunks, and batches of the running
//! attempt's events, so they are on disk before the study is and need not all be held in memory.

use std::{fs::File, os::fd::AsFd};

use super::{
    super::{
        child_study::ChildStudy,
        report_store::read_private_bounded,
        resident_observer::{
            AttemptResident, SharedResident, WINDOWS_FILE, archive, guard_events,
            release::LiveBatch, window_record,
        },
    },
    *,
};

/// The files of a running attempt's batches, superseded by the attempt's chunk once that is written.
pub fn live_name(window: usize, sequence: usize) -> String {
    format!("guard-events.live.{window:03}.{sequence:04}.json")
}

/// The batches of the first `windows` windows are superseded: their chunks hold the same events.
pub(super) fn remove_superseded(dir: &File, windows: usize) {
    for window in 0..windows {
        let mut sequence = 0;
        while crate::syscall::remove_file_at(dir.as_fd(), &live_name(window, sequence)).is_ok() {
            sequence += 1;
        }
    }
}

/// The files of the study's archive still to write. The first `released` windows have their chunks read back from disk and
/// only their size and digest kept (the files are already there, and the manifest names them); their events and epochs
/// are not parsed into memory (a consumer loads the one window it needs with
/// `load_window`). A chunk that cannot be read back is an error, never an empty window.
pub(super) fn archive_files(
    dir: &File,
    uid: u32,
    released: usize,
    windows: &[AttemptResident],
) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
    let (mut event_rows, mut window_rows) = (Vec::new(), Vec::new());
    for (index, window) in windows.iter().enumerate() {
        if index < released {
            // Read, checked to be one JSON value, summed up and let go: only its size and digest are kept.
            let read = |manifest: &str| -> anyhow::Result<archive::Row> {
                let name = archive::chunk_name(manifest, index);
                let bytes = read_private_bounded(dir, &name, uid, archive::MAX_CHUNK_BYTES)?;
                serde_json::from_slice::<serde::de::IgnoredAny>(&bytes)?;
                Ok(archive::Row::Written {
                    bytes: bytes.len() as u64,
                    sha256: stutter_core::hash::sha256_hex(&bytes),
                })
            };
            event_rows.push(read(guard_events::FILE)?);
            window_rows.push(read(WINDOWS_FILE)?);
        } else {
            let events = guard_events::record(std::slice::from_ref(window));
            event_rows.push(archive::Row::Held(serde_json::to_vec(&events[0])?));
            window_rows.push(archive::Row::Held(serde_json::to_vec(&window_record(
                window,
            ))?));
        }
    }
    let mut files = archive::encode_rows(guard_events::FILE, event_rows)?;
    files.extend(archive::encode_rows(WINDOWS_FILE, window_rows)?);
    Ok(files)
}

/// One window's raw events and epochs, read back from its chunks (written for every window of the study by then), so a
/// consumer holds one window's at a time and not the whole study's. `None` when a chunk is missing, unreadable or does
/// not hold them.
pub(super) fn load_window(
    dir: &File,
    uid: u32,
    index: usize,
) -> Option<(
    Vec<guard_events::GuardEvent>,
    Vec<super::super::action_epochs::Epoch>,
)> {
    let read = |manifest: &str| -> Option<serde_json::Value> {
        let name = archive::chunk_name(manifest, index);
        serde_json::from_slice(
            &read_private_bounded(dir, &name, uid, archive::MAX_CHUNK_BYTES).ok()?,
        )
        .ok()
    };
    // Through the one decoder: a chunk's source references resolve against its own table, never around it.
    let events = guard_events::decode_events(&read(guard_events::FILE)?)?;
    let epochs = serde_json::from_value(read(WINDOWS_FILE)?["epochs"].clone()).ok()?;
    Some((events, epochs))
}

impl DriverStudyAttempts {
    /// Write what can already be written. The manifest is published only with the whole study (`record_resident`), so
    /// no reader takes a partial archive for the study's.
    pub(super) fn stream_resident(&self, study: &ChildStudy) {
        let Some((resident, _)) = &self.resident else {
            return;
        };
        let Ok((studies, dir)) = open_dir(&self.campaign, STUDIES_DIR)
            .and_then(|studies| Ok((open_dir(&studies, dir_name(study))?, studies)))
            .map(|(dir, studies)| (studies, dir))
        else {
            return;
        };
        if let Err(error) = self.stream_ended(resident, &studies, &dir) {
            log::warn!("resident chunks not written yet: {error:#}");
        }
        let batch = resident
            .lock()
            .ok()
            .and_then(|observer| observer.live_batch());
        if let Some(batch) = batch {
            match self.stream_batch(&studies, &dir, &batch) {
                Ok(()) => {
                    if let Ok(mut observer) = resident.lock() {
                        observer.live_batch_written(batch.window, batch.sequence);
                    }
                }
                Err(error) => log::warn!("resident events not written yet: {error:#}"),
            }
        }
    }

    fn stream_ended(
        &self,
        resident: &SharedResident,
        studies: &File,
        dir: &File,
    ) -> anyhow::Result<()> {
        let there = |name: &str| crate::syscall::openat_nofollow(dir.as_fd(), name).is_ok();
        let (windows, released) = {
            let observer = resident
                .lock()
                .map_err(|_| anyhow::anyhow!("the resident observer is poisoned"))?;
            let ended = observer.finished();
            if ended.len() == observer.released() {
                return Ok(());
            }
            (ended.to_vec(), observer.released())
        };
        let mut files = Vec::new();
        for (index, window) in windows.iter().enumerate().skip(released) {
            let events = guard_events::record(std::slice::from_ref(window));
            for (manifest, bytes) in [
                (guard_events::FILE, serde_json::to_vec(&events[0])?),
                (WINDOWS_FILE, serde_json::to_vec(&window_record(window))?),
            ] {
                files.push((archive::chunk_name(manifest, index), bytes));
            }
        }
        let new: Vec<_> = files
            .iter()
            .filter(|(name, _)| !there(name))
            .cloned()
            .collect();
        super::super::campaign_budget::ensure_room(studies, dir, &self.parent, &new)?;
        // A file already there must hold these very bytes: another window's (one a crashed daemon left) is an error, and
        // nothing is released to be read back from it.
        archive::write(dir, self.parent.uid, &files)?;
        remove_superseded(dir, windows.len());
        resident
            .lock()
            .map_err(|_| anyhow::anyhow!("the resident observer is poisoned"))?
            .release_windows(windows.len());
        Ok(())
    }

    fn stream_batch(&self, studies: &File, dir: &File, batch: &LiveBatch) -> anyhow::Result<()> {
        let name = live_name(batch.window, batch.sequence);
        // The same encoding as the sealed chunk: a batch carries the descriptors its events name, under the same stable ids.
        let (events, sources) = guard_events::encode_events(&batch.events);
        let bytes = serde_json::to_vec(&serde_json::json!({
            "attempt": batch.attempt,
            "pid": batch.target.pid,
            "start_ticks": batch.target.start_ticks,
            "from": batch.from,
            "events": events,
            "sources": sources,
        }))?;
        let files = vec![(name, bytes)];
        super::super::campaign_budget::ensure_room(studies, dir, &self.parent, &files)?;
        archive::write(dir, self.parent.uid, &files)
    }
}
