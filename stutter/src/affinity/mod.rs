mod cpu_mask;
mod restore_file;
mod restore_record;
mod syscall;

#[cfg(test)]
mod tests;

pub use cpu_mask::CpuMask;
pub use restore_file::{default_restore_path, read_restore_records, restore_saved};
pub(crate) use restore_file::{load_restore_state, restore_saved_with_validation};
#[cfg(test)]
pub use restore_file::{save_merged_restore_state, save_restore_state};
#[cfg(test)]
pub use restore_record::restore_all;
pub use restore_record::{AffinityRecord, RestoreRecordStatus, RestoreState, RestoreSummary};
pub(crate) use restore_record::{
    own_left_masks, read_back, restore_identity_status_at, warn_inherited_threads,
};
pub use syscall::{read_allowed_mask, set_affinity};
#[cfg(test)]
pub use syscall::{read_allowed_mask_raw, set_affinity_raw};
