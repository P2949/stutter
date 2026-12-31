//! What the game reported about frame pacing. VSync, or an FPS cap the frames actually reach, holds a run at the cap
//! rather than at what the machine and the build can do, so such a run cannot compare builds (PLAN.md P3: freeze cap
//! and vsync).

use serde::{Deserialize, Serialize};

/// A frame this close to the cap's period was held by the cap.
const AT_CAP_TOLERANCE: f64 = 1.02;
/// The cap clips a run when more than one frame in this many was held by it.
const CLIPPED_ONE_IN: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FramePacing {
    pub vertical_sync: bool,
    /// The game's FPS cap; zero when it reports none.
    pub fps_cap: u32,
    pub cap_clips: bool,
}

impl FramePacing {
    /// VSync off and no cap, for fixtures that show a conforming run.
    #[cfg(test)]
    pub const UNPACED: Self = Self {
        vertical_sync: false,
        fps_cap: 0,
        cap_clips: false,
    };

    /// `None` when the result does not report both settings: nothing is assumed about an unreported one.
    pub fn of(data: &serde_json::Map<String, serde_json::Value>, times_ms: &[f64]) -> Option<Self> {
        let vertical_sync = data.get("verticalSync")?.as_bool()?;
        // The game writes -1 (every uncapped result observed on this host) when there is no cap.
        let fps_cap = match data.get("fpsClamp")?.as_i64()? {
            -1 | 0 => 0,
            cap => u32::try_from(cap).ok().filter(|cap| *cap <= 10_000)?,
        };
        let cap_clips = fps_cap > 0 && {
            let held = 1000.0 / f64::from(fps_cap) * AT_CAP_TOLERANCE;
            times_ms.iter().filter(|time| **time <= held).count() * CLIPPED_ONE_IN > times_ms.len()
        };
        Some(Self {
            vertical_sync,
            fps_cap,
            cap_clips,
        })
    }

    pub fn limits_the_result(&self) -> bool {
        self.vertical_sync || self.cap_clips
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pacing(vsync: bool, cap: u32, times: &[f64]) -> Option<FramePacing> {
        let data = serde_json::json!({ "verticalSync": vsync, "fpsClamp": cap });
        FramePacing::of(data.as_object().unwrap(), times)
    }

    #[test]
    fn a_cap_counts_only_when_the_frames_reach_it() {
        // 154 FPS is a 6.49 ms period. Frames far slower than that are not held by it.
        let slow = [16.0; 100];
        assert!(!pacing(false, 154, &slow).unwrap().limits_the_result());
        let mut some = slow.to_vec();
        some[..5].fill(6.5);
        assert!(!pacing(false, 154, &some).unwrap().cap_clips);
        some[5] = 6.5;
        assert!(pacing(false, 154, &some).unwrap().cap_clips);
        assert!(!pacing(false, 0, &[1.0; 100]).unwrap().limits_the_result());
        assert!(pacing(true, 0, &slow).unwrap().limits_the_result());
    }

    #[test]
    fn the_games_own_value_for_no_cap_is_no_cap() {
        let data = serde_json::json!({ "verticalSync": false, "fpsClamp": -1 });
        let read = FramePacing::of(data.as_object().unwrap(), &[1.0; 100]).unwrap();
        assert_eq!((read.fps_cap, read.cap_clips), (0, false));
        let data = serde_json::json!({ "verticalSync": false, "fpsClamp": -2 });
        assert_eq!(FramePacing::of(data.as_object().unwrap(), &[16.0]), None);
    }

    #[test]
    fn an_unreported_setting_proves_nothing() {
        let data = serde_json::json!({ "verticalSync": false });
        assert_eq!(FramePacing::of(data.as_object().unwrap(), &[16.0]), None);
    }
}
