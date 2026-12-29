//! Diagnosis assembly and public re-exports; implementation lives in focused child modules.

mod anchor;
mod candidate;
mod evidence;
mod evidence_chain;
mod model;
mod orchestrator;
mod wording;

pub(crate) use anchor::{select_anchor, select_anchor_for_diagnosis};
pub(crate) use model::{BLOCK_IO_SIGNIFICANT_NS, IRQ_SIGNIFICANT_NS};
pub use model::{
    CandidateRejection, CausalConfidence, ClusterAnchor, ClusterAnchorKind, Confidence, Diagnosis,
    DiagnosisCandidate, DiagnosisConfig, DiagnosisThresholdDoc, EvidenceChain, EvidenceChainKind,
    EvidenceChainNode, EvidenceChainNodeKind, EvidenceItem, EvidenceKind, FrameDiagnosis,
    LiveDiagnosisEntry, StutterCause,
};
pub(crate) use orchestrator::{diagnose_cluster, diagnose_cluster_with_config};

#[cfg(test)]
mod tests;
