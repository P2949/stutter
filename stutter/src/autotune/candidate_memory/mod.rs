mod collision;
mod decay;
mod diagnostics;
pub(crate) mod key;
mod model;
pub(crate) mod persistence;

pub(crate) use key::CandidateContextHashInput;
pub(crate) use model::{
    CandidateMemory, CandidateMemoryRecord, CandidateMemoryResult, CandidateResultRecordInput,
};

#[cfg(test)]
mod cooldown_snapshot_tests;
#[cfg(test)]
mod legacy_tests;
#[cfg(test)]
mod tests;
