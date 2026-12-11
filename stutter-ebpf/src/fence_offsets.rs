//! Where the DRM fence tracepoints keep a fence's identity, set by the loader.

use stutter_common::{DRM_FENCE_PROVIDER_DMA_FENCE, DRM_GPU_ROLE_UNKNOWN};

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_WAIT_START_CONTEXT_OFFSET: u32 = 0;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_WAIT_START_SEQNO_OFFSET: u32 = 0;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_WAIT_START_TIMELINE_OFFSET: u32 = 0;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_WAIT_DONE_CONTEXT_OFFSET: u32 = 0;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_WAIT_DONE_SEQNO_OFFSET: u32 = 0;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_WAIT_DONE_TIMELINE_OFFSET: u32 = 0;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_SIGNAL_CONTEXT_OFFSET: u32 = 0;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_SIGNAL_SEQNO_OFFSET: u32 = 0;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_SIGNAL_TIMELINE_OFFSET: u32 = 0;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_WAIT_START_PROVIDER: u32 = DRM_FENCE_PROVIDER_DMA_FENCE;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_WAIT_START_GPU_ROLE: u32 = DRM_GPU_ROLE_UNKNOWN;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_WAIT_DONE_PROVIDER: u32 = DRM_FENCE_PROVIDER_DMA_FENCE;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_WAIT_DONE_GPU_ROLE: u32 = DRM_GPU_ROLE_UNKNOWN;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_SIGNAL_PROVIDER: u32 = DRM_FENCE_PROVIDER_DMA_FENCE;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_SIGNAL_GPU_ROLE: u32 = DRM_GPU_ROLE_UNKNOWN;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_WAIT_START_ID_SIZE: u32 = 0;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_WAIT_DONE_ID_SIZE: u32 = 0;

#[unsafe(no_mangle)]
pub(crate) static mut DRM_FENCE_SIGNAL_ID_SIZE: u32 = 0;
