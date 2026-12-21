//! Privilege hygiene for children. Two shapes: a *profiling* child (campaign UID, a fixed
//! minimal capability set) and a *workload* child (campaign UID, no capabilities at all). The
//! drop is explicit rather than relying on implicit exec capability transitions.
use std::{os::unix::process::CommandExt, process::Command};

use crate::sys::{self, CapSets};

pub const CAP_DAC_READ_SEARCH: u32 = 2;
pub const CAP_SETPCAP: u32 = 8;
pub const CAP_SYS_NICE: u32 = 23;
pub const CAP_SYS_RESOURCE: u32 = 24;
pub const CAP_PERFMON: u32 = 38;
pub const CAP_BPF: u32 = 39;
/// Highest capability number this runner reasons about (covers every kernel in use).
const LAST_CAPABILITY: u32 = 63;

/// A set of capabilities as a bitmask.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CapabilitySet(pub u64);

impl CapabilitySet {
    pub fn of(capabilities: &[u32]) -> Self {
        Self(
            capabilities
                .iter()
                .fold(0, |mask, cap| mask | (1_u64 << cap)),
        )
    }
    pub fn contains(self, capability: u32) -> bool {
        self.0 & (1_u64 << capability) != 0
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// The capabilities a profiling suite needs: BPF, perf and rlimit overrides; contention-
/// generating suites additionally need scheduler priority.
pub fn profiling_capabilities(needs_scheduler_priority: bool) -> CapabilitySet {
    // CAP_DAC_READ_SEARCH only reads: tracefs (tracepoint formats) is root-only on most hosts.
    let mut caps = vec![CAP_BPF, CAP_PERFMON, CAP_SYS_RESOURCE, CAP_DAC_READ_SEARCH];
    if needs_scheduler_priority {
        caps.push(CAP_SYS_NICE);
    }
    CapabilitySet::of(&caps)
}

/// Identity to assume before exec; `None` keeps the current uid/gid (non-root callers).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Identity {
    pub uid: u32,
    pub gid: u32,
}

/// Configures `command` so the child runs with exactly `capabilities` (possibly none) and
/// `no_new_privs`, as `identity` when given. Runs between fork and exec.
pub fn restrict_child(
    command: &mut Command,
    identity: Option<Identity>,
    capabilities: CapabilitySet,
) {
    restrict_child_in_cgroup(command, identity, capabilities, None);
}

/// Like [`restrict_child`], and first (while still privileged, before anything runs in the child)
/// moves the child into the cgroup whose `cgroup.procs` file is `attach`. The child therefore never
/// observes any other cgroup, so a suite that derives its delegated subtree from
/// `/proc/self/cgroup` cannot race the move.
pub fn restrict_child_in_cgroup(
    command: &mut Command,
    identity: Option<Identity>,
    capabilities: CapabilitySet,
    attach: Option<std::ffi::CString>,
) {
    // SAFETY: the closure only performs raw syscalls (async-signal-safe, no allocation, no locks;
    // the path was built before the fork), which is what `pre_exec` requires after fork.
    unsafe {
        command.pre_exec(move || {
            if let Some(path) = &attach {
                sys::join_cgroup(path)?;
            }
            apply_to_current_process(identity, capabilities)
        });
    }
}

/// A child with no capabilities whatsoever (external workloads, game processes, fio, ...).
pub fn drop_all_privileges(command: &mut Command, identity: Option<Identity>) {
    restrict_child(command, identity, CapabilitySet::default());
}

/// The sequence applied in the child. Order matters: the bounding set is trimmed while the
/// process still holds CAP_SETPCAP, ids change with KEEPCAPS so the wanted capabilities
/// survive, then the sets and ambient capabilities are set exactly.
fn apply_to_current_process(
    identity: Option<Identity>,
    capabilities: CapabilitySet,
) -> std::io::Result<()> {
    let privileged = sys::effective_uid() == 0;
    if privileged {
        drop_bounding_set(capabilities, sys::drop_bounding, sys::bounding_capabilities)?;
    }
    if let Some(identity) = identity {
        sys::keep_caps_across_setuid(true)?;
        sys::become_user(identity.uid, identity.gid)?;
    }
    sys::set_capabilities(CapSets {
        effective: capabilities.0,
        permitted: capabilities.0,
        inheritable: capabilities.0,
    })?;
    sys::clear_ambient()?;
    raise_wanted_ambient(capabilities, sys::raise_ambient)?;
    sys::keep_caps_across_setuid(false)?;
    sys::set_no_new_privs()
}

/// Raises each wanted capability as an ambient one, in numeric order, and stops at the first refusal: a capability the
/// child was meant to keep but could not is an error, never a silently weaker child.
fn raise_wanted_ambient(
    capabilities: CapabilitySet,
    mut raise: impl FnMut(u32) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for capability in 0..=LAST_CAPABILITY {
        if capabilities.contains(capability) {
            raise(capability)?;
        }
    }
    Ok(())
}

fn drop_bounding_set(
    capabilities: CapabilitySet,
    mut drop: impl FnMut(u32) -> std::io::Result<()>,
    readback: impl FnOnce() -> std::io::Result<u64>,
) -> std::io::Result<()> {
    for capability in 0..=LAST_CAPABILITY {
        if !capabilities.contains(capability)
            && let Err(error) = drop(capability)
            && error.raw_os_error() != Some(libc::EINVAL)
        {
            return Err(error);
        }
    }
    let actual = readback()?;
    if actual != capabilities.0 {
        return Err(std::io::Error::other(format!(
            "capability bounding set mismatch: expected {:#x}, found {actual:#x}",
            capabilities.0
        )));
    }
    Ok(())
}

#[cfg(test)]
mod bounding_set_tests {
    use super::*;

    #[test]
    fn unsupported_capability_numbers_are_ignored_but_other_drop_errors_fail() {
        let wanted = CapabilitySet::of(&[CAP_SYS_NICE]);
        assert!(
            drop_bounding_set(
                wanted,
                |_| Err(std::io::Error::from_raw_os_error(libc::EINVAL)),
                || Ok(wanted.0)
            )
            .is_ok()
        );
        assert_eq!(
            drop_bounding_set(
                wanted,
                |_| Err(std::io::Error::from_raw_os_error(libc::EPERM)),
                || Ok(wanted.0)
            )
            .unwrap_err()
            .raw_os_error(),
            Some(libc::EPERM)
        );
    }

    #[test]
    fn an_ambient_raise_the_kernel_refuses_fails_the_child_and_stops_at_that_capability() {
        let wanted = CapabilitySet::of(&[CAP_SYS_NICE, CAP_DAC_READ_SEARCH]);
        let mut raised = Vec::new();
        assert!(
            raise_wanted_ambient(wanted, |capability| {
                raised.push(capability);
                Ok(())
            })
            .is_ok()
        );
        assert_eq!(raised, vec![CAP_DAC_READ_SEARCH, CAP_SYS_NICE]);
        let mut attempted = Vec::new();
        let refused = raise_wanted_ambient(wanted, |capability| {
            attempted.push(capability);
            Err(std::io::Error::from_raw_os_error(libc::EPERM))
        })
        .unwrap_err();
        assert_eq!(refused.raw_os_error(), Some(libc::EPERM));
        assert_eq!(
            attempted,
            vec![CAP_DAC_READ_SEARCH],
            "no later capability is tried after a refusal"
        );
        // An empty set raises nothing and cannot fail.
        assert!(
            raise_wanted_ambient(CapabilitySet::of(&[]), |_| unreachable!("nothing wanted"))
                .is_ok()
        );
    }

    #[test]
    fn bounding_set_readback_must_match_the_requested_capabilities() {
        let wanted = CapabilitySet::of(&[CAP_SYS_NICE]);
        assert!(drop_bounding_set(wanted, |_| Ok(()), || Ok(wanted.0)).is_ok());
        assert!(drop_bounding_set(wanted, |_| Ok(()), || Ok(u64::MAX)).is_err());
    }
}
