//! How the guard names the launch in its attempt marker and retires an interrupted one.

use super::{GpuGuard, marker};

impl GpuGuard {
    /// Names the unit about to be launched, for the marker the next `begin_attempt` publishes.
    pub fn name_launch(&mut self, unit: String) {
        self.launch_unit = Some(unit);
    }

    /// Retire the reviewed interrupted attempt, if any. `false` when a marker remains that must block. In the boot
    /// that wrote it, review is not enough: the marker's launch must also be proven settled (A45-07).
    pub(super) fn retire_reviewed_attempt(&self, running_boot: &str) -> bool {
        let marker::State::Active { hash16, .. } = marker::read_state(&self.state_dir) else {
            return matches!(marker::read_state(&self.state_dir), marker::State::Clear);
        };
        let reviewed = self
            .acknowledgements()
            .iter()
            .any(|(id, hash)| id == marker::ACK_STEM && *hash == hash16);
        if !reviewed {
            return false;
        }
        matches!(
            marker::retire_reviewed(
                &self.state_dir,
                &hash16,
                running_boot,
                marker::is_settled(&self.state_dir, &hash16),
            ),
            Ok(marker::Retirement::Retired)
        )
    }
}
