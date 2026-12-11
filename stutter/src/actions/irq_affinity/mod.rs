mod apply;
mod model;
mod sysfs;
mod validate;
pub(crate) use sysfs::normalize_affinity;

#[cfg(test)]
mod tests;

pub(crate) use apply::IrqAffinityRollbackHandler;
pub use model::{IrqAffinityAction, IrqAffinityEvidence, IrqAffinityPolicy, IrqAffinityRisk};
