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

    /// Archive the study's raw files within what the operator's evidence budget still allows.
    pub(super) fn archive_raw(
        &self,
        study_dir: &std::fs::File,
        evidence: &std::collections::BTreeMap<u32, super::super::report::AttemptEvidenceV1>,
    ) -> anyhow::Result<()> {
        let studies = open_dir(&self.campaign, super::STUDIES_DIR)?;
        let (used, limit) = super::super::campaign_budget::evidence_room(&studies, &self.parent)?;
        super::super::raw_archive::archive_within(
            study_dir,
            evidence,
            &*self.results_for,
            &mut super::super::raw_archive::Room { used, limit },
        )
    }
}
