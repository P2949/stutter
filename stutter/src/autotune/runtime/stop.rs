use super::*;
use crate::daemon::state::DaemonState;

impl AutotuneRuntime {
    /// A stop leaves nothing applied: the active experiment reverts and every kept action rolls
    /// back. A kept action that cannot be restored stays in the durable ledger for startup
    /// recovery, and the stop reports it as a failure.
    pub fn rollback_on_stop(&mut self, reason: &str) -> anyhow::Result<Option<DaemonState>> {
        if !self.has_active_experiment() && !self.has_kept_actions() {
            return Ok(None);
        }

        let experiment_result = if self.has_active_experiment() {
            self.rollback_live_experiment(crate::audit::unix_nanos_now(), reason)
        } else {
            Ok(())
        };
        let kept_result = self.release_kept_actions(reason);
        let mut errors = Vec::new();
        match experiment_result {
            Err(error) => errors.push(format!("active experiment rollback failed: {error:#}")),
            // A rollback whose verification failed returns an outcome, not an error, and keeps the experiment.
            Ok(()) if self.has_active_experiment() => errors.push(
                "active experiment rollback was not verified; it remains recoverable".to_owned(),
            ),
            Ok(()) => {}
        }
        let failed = match kept_result {
            Ok(failed) => failed,
            Err(error) => {
                errors.push(format!("kept action rollback failed: {error:#}"));
                0
            }
        };
        if failed > 0 {
            errors.push(format!(
                "{failed} kept action(s) remain recoverable in the ledger"
            ));
        }
        anyhow::ensure!(
            errors.is_empty(),
            "stop restoration incomplete: {}",
            errors.join("; ")
        );

        Ok(Some(self.daemon_state_snapshot()))
    }
}
