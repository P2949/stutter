//! A managed capture's frames against what the resident observer saw (PLAN T-06): every frame the runtime placed from a
//! source during an attempt of the capture's process is one of the archived log's frames, by its own frame time.

use std::{collections::BTreeMap, fs::File};

use super::{
    managed_capture::ManagedCaptureRecordV1,
    resident_observer::{
        archive,
        guard_events::{self, GuardEvent},
    },
};

/// A frame time to the nanosecond, so a decimal round trip cannot tell one frame from itself.
fn key(frametime_ms: f64) -> u64 {
    (frametime_ms * 1e6).round() as u64
}

/// Whether the study's sealed events of the capture's process hold no frame the log lacks. A study that archived no
/// events has nothing to compare.
pub(super) fn resident_frames_within(
    study_dir: &File,
    uid: u32,
    record: &ManagedCaptureRecordV1,
    log: &[u8],
) -> anyhow::Result<bool> {
    let mut left: BTreeMap<u64, u64> = BTreeMap::new();
    for frametime_ms in crate::mangohud::frame_times(log)? {
        *left.entry(key(frametime_ms)).or_default() += 1;
    }
    let mut within = true;
    let walked = archive::for_each_chunk(
        study_dir,
        guard_events::FILE,
        uid,
        archive::MAX_ARCHIVE_BYTES,
        |_, row| {
            if row["pid"].as_u64() != Some(u64::from(record.pid))
                || row["start_ticks"].as_u64() != Some(record.start_ticks)
            {
                return Ok(());
            }
            let events = guard_events::decode_events(&row)
                .ok_or_else(|| anyhow::anyhow!("the attempt's events cannot be read"))?;
            for event in events {
                // A frame with no origin is the monitor's own description, not the capture's source.
                if let GuardEvent::Frame {
                    origin: Some(_),
                    event,
                    ..
                } = event
                {
                    match left.get_mut(&key(event.frametime_ms)) {
                        Some(count) if *count > 0 => *count -= 1,
                        _ => within = false,
                    }
                }
            }
            Ok(())
        },
    );
    match walked {
        Ok(_) => Ok(within),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(true)
        }
        Err(error) => Err(error),
    }
}
