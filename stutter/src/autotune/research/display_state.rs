//! The display a study was measured on: every output the compositor manages, with its connector,
//! mode, refresh and adaptive-sync state (PLAN.md P3: freeze VRR, display and output; per-block
//! drift of display, HZ, cap or VRR splits the cohort). Serial numbers are not read.

use serde::{Deserialize, Serialize};

#[cfg(any(feature = "wayland-probe", test))]
const MAX_OUTPUTS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputState {
    /// The connector name, such as `DP-3`.
    pub connector: String,
    pub make: String,
    pub model: String,
    pub enabled: bool,
    /// The current mode in pixels and millihertz; zero for a disabled output.
    pub width: u32,
    pub height: u32,
    pub refresh_millihertz: u32,
    /// Whether variable refresh is on; `None` when the compositor does not say.
    pub adaptive_sync: Option<bool>,
    pub x: i32,
    pub y: i32,
    /// The `wl_output` transform number (0 is unrotated).
    pub transform: u32,
    pub scale_thousandths: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplaySnapshot {
    /// Sorted by connector.
    pub outputs: Vec<OutputState>,
}

impl DisplaySnapshot {
    /// Refuses a snapshot that cannot describe a display a game was shown on: no output, too
    /// many, a connector twice, or an enabled output without a mode or adaptive-sync state.
    #[cfg(any(feature = "wayland-probe", test))]
    pub fn new(mut outputs: Vec<OutputState>) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !outputs.is_empty() && outputs.len() <= MAX_OUTPUTS,
            "display output count out of range"
        );
        outputs.sort_by(|a, b| a.connector.cmp(&b.connector));
        anyhow::ensure!(
            outputs.windows(2).all(|w| w[0].connector != w[1].connector),
            "a display connector is reported twice"
        );
        anyhow::ensure!(
            outputs.iter().any(|output| output.enabled),
            "no display output is enabled"
        );
        for output in &outputs {
            anyhow::ensure!(!output.connector.is_empty(), "an output has no connector");
            anyhow::ensure!(
                !output.enabled
                    || (output.width > 0
                        && output.height > 0
                        && output.refresh_millihertz > 0
                        && output.adaptive_sync.is_some()),
                "the state of enabled output {} is incomplete",
                output.connector
            );
        }
        Ok(Self { outputs })
    }

    pub fn sha256(&self) -> anyhow::Result<String> {
        Ok(stutter_core::hash::sha256_hex(&serde_json::to_vec(self)?))
    }
}

/// The outputs of the user's active graphical session, as they are now.
#[cfg(feature = "wayland-probe")]
pub(crate) fn current(uid: u32) -> anyhow::Result<DisplaySnapshot> {
    super::desktop_idle::outputs::observe_displays(uid)
}

/// A build without the compositor client cannot read the display, so it cannot vouch for it.
#[cfg(not(feature = "wayland-probe"))]
pub(crate) fn current(_uid: u32) -> anyhow::Result<DisplaySnapshot> {
    anyhow::bail!("this build cannot read the display")
}

#[cfg(test)]
#[path = "display_state_tests.rs"]
mod tests;
