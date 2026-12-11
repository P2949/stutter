use stutter_common::DROP_CPU_ACCOUNTING_UNTRACKED;

use crate::{
    drop_counters::increment_drop_counter,
    maps::{CPU_RUNNABLE_DEPTH, RUNNABLE_TASK_CPU, TARGET_PENDING_WAKEUPS},
    target_filter::valid_cpu,
};

#[inline(always)]
pub(crate) fn read_cpu_runnable_depth(cpu: u32) -> u32 {
    if !valid_cpu(cpu) {
        return 0;
    }
    clamped_count(CPU_RUNNABLE_DEPTH.get(cpu).copied().unwrap_or(0))
}

/// A decrement whose increment was never seen wraps below zero; that reads as none.
#[inline(always)]
pub(crate) fn clamped_count(raw: u32) -> u32 {
    if (raw as i32) < 0 { 0 } else { raw }
}

/// Waker and switching CPUs update the same slot, so the change must be a single atomic add.
#[inline(always)]
fn add_to_count(slot: *mut u32, delta: u32) {
    // `core` offers no atomic types on this target, so this is the BPF atomic add itself.
    #[cfg(target_arch = "bpf")]
    unsafe {
        core::arch::asm!(
            "lock *(u32 *)({slot} + 0) += {delta}",
            slot = in(reg) slot,
            delta = in(reg) u64::from(delta),
            options(nostack),
        );
    }
    #[cfg(not(target_arch = "bpf"))]
    unsafe { core::sync::atomic::AtomicU32::from_ptr(slot) }
        .fetch_add(delta, core::sync::atomic::Ordering::Relaxed);
}

#[inline(always)]
pub(crate) fn increment_cpu_runnable_depth(cpu: u32) {
    if !valid_cpu(cpu) {
        return;
    }
    if let Some(depth) = CPU_RUNNABLE_DEPTH.get_ptr_mut(cpu) {
        add_to_count(depth, 1);
    }
}

#[inline(always)]
pub(crate) fn decrement_cpu_runnable_depth(cpu: u32) {
    if !valid_cpu(cpu) {
        return;
    }
    if let Some(depth) = CPU_RUNNABLE_DEPTH.get_ptr_mut(cpu) {
        add_to_count(depth, u32::MAX);
    }
}

#[inline(always)]
pub(crate) fn mark_task_runnable(pid: u32, target_cpu: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if !valid_cpu(target_cpu) {
        increment_drop_counter(DROP_CPU_ACCOUNTING_UNTRACKED);
        return false;
    }

    match unsafe { RUNNABLE_TASK_CPU.get(pid).copied() } {
        Some(old_cpu) if old_cpu == target_cpu => {
            // Already counted on the same CPU.
            true
        }
        Some(old_cpu) => {
            // Migrated while runnable. Update the reverse map before moving the
            // depth count so insert failure cannot leave the old CPU undercounted.
            if RUNNABLE_TASK_CPU.insert(pid, target_cpu, 0).is_err() {
                increment_drop_counter(DROP_CPU_ACCOUNTING_UNTRACKED);
                return false;
            }
            decrement_cpu_runnable_depth(old_cpu);
            increment_cpu_runnable_depth(target_cpu);
            true
        }
        None => {
            // Install the reverse map before incrementing depth so map pressure
            // cannot create a count that no later switch/exit path can remove.
            if RUNNABLE_TASK_CPU.insert(pid, target_cpu, 0).is_err() {
                increment_drop_counter(DROP_CPU_ACCOUNTING_UNTRACKED);
                return false;
            }
            increment_cpu_runnable_depth(target_cpu);
            true
        }
    }
}

#[inline(always)]
pub(crate) fn mark_task_running(pid: u32, current_cpu: u32) {
    if pid == 0 {
        return;
    }

    if let Some(stored_cpu) = unsafe { RUNNABLE_TASK_CPU.get(pid).copied() } {
        let cpu_to_decrement = if valid_cpu(stored_cpu) {
            stored_cpu
        } else {
            current_cpu
        };
        decrement_cpu_runnable_depth(cpu_to_decrement);
        let _ = RUNNABLE_TASK_CPU.remove(pid);
    }
}

#[inline(always)]
pub(crate) fn remove_runnable_task_if_present(pid: u32) {
    if pid == 0 {
        return;
    }
    if let Some(cpu) = unsafe { RUNNABLE_TASK_CPU.get(pid).copied() } {
        decrement_cpu_runnable_depth(cpu);
        let _ = RUNNABLE_TASK_CPU.remove(pid);
    }
}

pub(crate) fn increment_target_pending(cpu: u32) {
    if !valid_cpu(cpu) {
        increment_drop_counter(DROP_CPU_ACCOUNTING_UNTRACKED);
        return;
    }
    if let Some(depth) = TARGET_PENDING_WAKEUPS.get_ptr_mut(cpu) {
        add_to_count(depth, 1);
    }
}

pub(crate) fn decrement_target_pending(cpu: u32) {
    if !valid_cpu(cpu) {
        return;
    }
    if let Some(depth) = TARGET_PENDING_WAKEUPS.get_ptr_mut(cpu) {
        add_to_count(depth, u32::MAX);
    }
}
