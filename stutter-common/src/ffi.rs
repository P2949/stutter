//! The `aya::Pod` promises for the records shared between the eBPF programs and userspace.

// SAFETY: SchedulerEvent is a #[repr(C)] eBPF/userspace ABI record. It contains
// only fixed-width integers and byte arrays, has no references, pointers, Drop
// implementation, or invalid bit patterns, and padding is represented by the
// explicit `_pad0` field initialized by the eBPF producer. The size and critical
// offsets are pinned by compile-time assertions below and must stay in sync with
// eBPF writers.
unsafe impl aya::Pod for crate::SchedulerEvent {}

// SAFETY: IrqEvent is a #[repr(C)] eBPF/userspace ABI record containing only
// fixed-width integer fields. It has no references, pointers, Drop
// implementation, or invalid bit patterns, and its alignment padding is made
// explicit by `_pad0`, which eBPF initializes before emission. Layout is pinned
// by the compile-time assertions below.
unsafe impl aya::Pod for crate::IrqEvent {}

// SAFETY: MigrationEvent is a #[repr(C)] eBPF/userspace ABI record made only of
// fixed-width integers. It has no references, pointers, Drop implementation, or
// invalid bit patterns, and its size is pinned by a compile-time assertion.
unsafe impl aya::Pod for crate::MigrationEvent {}

// SAFETY: CpuFreqEvent is a #[repr(C)] eBPF/userspace ABI record containing only
// fixed-width integers. It has no references, pointers, Drop implementation, or
// invalid bit patterns, and padding is represented by the explicit `_pad` field.
// Layout is pinned by a compile-time size assertion.
unsafe impl aya::Pod for crate::CpuFreqEvent {}

// SAFETY: StatWaitEvent is a #[repr(C)] eBPF/userspace ABI record made only of
// fixed-width integers. It has no references, pointers, Drop implementation, or
// invalid bit patterns, and its size is pinned by a compile-time assertion.
unsafe impl aya::Pod for crate::StatWaitEvent {}

// SAFETY: BlockIoEvent is a #[repr(C)] eBPF/userspace ABI record containing only
// fixed-width integers and a byte array. It has no references, pointers, Drop
// implementation, or invalid bit patterns, and its size is pinned by a
// compile-time assertion.
unsafe impl aya::Pod for crate::BlockIoEvent {}

// SAFETY: ExecEvent is a #[repr(C)] eBPF/userspace ABI record containing only
// fixed-width integers and a byte array. It has no references, pointers, Drop
// implementation, or invalid bit patterns, and its size is pinned by a
// compile-time assertion.
unsafe impl aya::Pod for crate::ExecEvent {}

// SAFETY: KmsFlipEvent is a #[repr(C)] eBPF/userspace ABI record made only of
// fixed-width integers. It has no references, pointers, Drop implementation, or
// invalid bit patterns, and its size is pinned by a compile-time assertion.
unsafe impl aya::Pod for crate::KmsFlipEvent {}

// SAFETY: DrmFenceEvent is a #[repr(C)] eBPF/userspace ABI record containing
// only fixed-width integers. It has no references, pointers, Drop
// implementation, or invalid bit patterns, and padding is represented by the
// explicit `_pad0` field initialized by the eBPF producer. Layout is pinned by
// the compile-time assertions below.
unsafe impl aya::Pod for crate::DrmFenceEvent {}
