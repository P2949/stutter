//! Durable charging for a completed child study.

use super::{DriverStudyAttempts, dir_name, open_dir};
use crate::autotune::research::{child_study::ChildStudy, driver::Driver};

impl DriverStudyAttempts {
    /// Record what a finished child spent of the campaign's active-time and evidence budgets.
    pub(super) fn record_budget(&self, study: &ChildStudy, driver: &Driver) -> anyhow::Result<()> {
        let studies = open_dir(&self.campaign, super::STUDIES_DIR)?;
        let dir = open_dir(&studies, dir_name(study))?;
        let evidence = open_dir(&dir, "evidence")?;
        super::super::campaign_budget::record(
            &dir,
            &evidence,
            self.parent.uid,
            driver.child_active_seconds(),
        )
    }
}
