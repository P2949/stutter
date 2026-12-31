mod acceptance;
mod evidence;
mod executor;
mod journal;
pub(crate) use journal::{discard_experiment_restore_file, reserve_experiment_restore_path};
mod kept_rollback;
mod lifecycle;
mod manager;
mod observation_study;
pub use observation_study::{KpiObservationStudyConfig, KpiObservationStudyEvidence};
pub(crate) mod inherited;
mod model;
pub(crate) mod restoration;
mod rollback;
mod scoring;
mod stale;
#[cfg(test)]
mod tests;

pub(crate) use acceptance::FaultInjectingExecutor;
pub(crate) use executor::{LiveExperimentActionExecutor, RuntimeLiveExperimentActionExecutor};
pub use manager::LiveExperimentManager;
pub(crate) use manager::LiveExperimentRuntimeState;
pub(crate) use model::LiveExperimentOutcome;
pub use model::{
    LiveExperiment, LiveExperimentEvent, LiveExperimentHistoryContext, LiveExperimentManagerInput,
};

#[cfg(test)]
pub(crate) use crate::autotune::{
    comparison::ExperimentResult, controller_journal::ControllerJournalState,
    state::ControllerPhase,
};
