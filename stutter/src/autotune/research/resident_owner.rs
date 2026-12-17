//! What other tools that tune the machine were doing while an attempt ran. Whether each answered is counted for the
//! crosswalk; what each answered is kept too, as one counter per distinct value, so that a change of owner policy within
//! an attempt, or between the two attempts of a pair, can be seen.

use std::collections::{BTreeMap, BTreeSet};

use super::{AttemptResident, ResidentObserver, guard_events::GuardEvent};
use crate::autotune::research::child_verify::AttemptProcess;

/// The prefix of a counter that names one value an owner reported.
pub const VALUE_PREFIX: &str = "owner_value:";

/// The owner values a window saw.
pub fn values(host: &BTreeMap<String, u64>) -> BTreeSet<&str> {
    host.keys()
        .filter_map(|name| name.strip_prefix(VALUE_PREFIX))
        .collect()
}

/// Whether two windows ran under one and the same owner policy: each tool showed at most one value, and both windows the
/// same ones.
pub fn same_policy(off: &BTreeMap<String, u64>, on: &BTreeMap<String, u64>) -> bool {
    let steady = |values: &BTreeSet<&str>| {
        let mut tools = BTreeSet::new();
        values
            .iter()
            .all(|value| tools.insert(value.split_once('=').map_or(*value, |(tool, _)| tool)))
    };
    let (off, on) = (values(off), values(on));
    steady(&off) && off == on
}

impl AttemptResident {
    /// Whether this window watched exactly this try of a slot. An interrupted earlier try keeps the slot number.
    pub fn observes(&self, process: &AttemptProcess) -> bool {
        self.attempt == Some(process.slot)
            && self.target.pid == process.pid
            && self.target.start_ticks == process.start_ticks
    }
}

impl ResidentObserver {
    /// Watch these workers of the campaign's load; an empty list stops watching.
    pub fn watch_load(&mut self, workers: Vec<(u32, u64)>) {
        self.watched_load = workers;
    }

    /// Read each watched worker now, from the observer's own side: CPU time consumed and the CPUs it may use. A worker
    /// that is not the process it was is not read.
    pub fn observe_load(&mut self) {
        let at = self.now();
        self.observe_load_at(at);
    }

    pub fn observe_load_at(&mut self, at: u64) {
        let root = self
            .host_root
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from("/"));
        let readings: Vec<_> = self
            .watched_load
            .iter()
            .filter_map(|&(pid, start_ticks)| {
                load_reading(&root.join("proc"), at, pid, start_ticks)
            })
            .collect();
        if let Some(running) = self.running.as_mut() {
            for reading in readings {
                running.keep(reading);
            }
        }
    }

    /// One reading of the tools' own D-Bus owner state while the attempt runs: counted for a tool when its bus gave a definite
    /// answer (running, or not running), never when the bus or the property could not be read.
    pub fn observe_owner_states(&mut self, states: &crate::integrations::exact::ExactOwnerStates) {
        use crate::integrations::exact::Exact;
        let Some(running) = self.running.as_mut() else {
            return;
        };
        let answered = [
            (
                "owner_gamemode_samples",
                !matches!(states.gamemode_clients, Exact::Unreachable(_)),
            ),
            (
                "owner_scx_loader_samples",
                !matches!(states.scx_loader_scheduler, Exact::Unreachable(_)),
            ),
        ];
        for (name, counted) in answered {
            let slot = running.host.entry(name.to_owned()).or_insert(0);
            *slot = slot.saturating_add(u64::from(counted));
        }
        fn value<T: std::fmt::Display>(state: &Exact<T>) -> Option<String> {
            match state {
                Exact::Present(value) => Some(value.to_string()),
                Exact::Absent => Some("absent".to_owned()),
                Exact::Unreachable(_) => None,
            }
        }
        for (tool, answer) in [
            ("gamemode", value(&states.gamemode_clients)),
            ("scx", value(&states.scx_loader_scheduler)),
            ("power_profile", value(&states.power_profile)),
        ] {
            let Some(answer) = answer else {
                continue;
            };
            let slot = running
                .host
                .entry(format!("{VALUE_PREFIX}{tool}={answer}"))
                .or_insert(0);
            *slot = slot.saturating_add(1);
        }
    }

    /// One look at which known tuning daemons run (the process probe the controller already uses): counted for a tool when
    /// `/proc` was readable, so the answer 'running' or 'not running' is definite, never when the state is unknown.
    pub fn observe_owner_report(&mut self, report: &crate::integrations::OwnerReport) {
        use crate::integrations::{Daemon, KnownOwner};
        let Some(running) = self.running.as_mut() else {
            return;
        };
        for (name, owner) in [
            ("owner_ananicy_samples", KnownOwner::AnanicyCpp),
            ("owner_system76_samples", KnownOwner::System76Scheduler),
            ("owner_tuned_samples", KnownOwner::Tuned),
            ("owner_bpftune_samples", KnownOwner::Bpftune),
        ] {
            let slot = running.host.entry(name.to_owned()).or_insert(0);
            *slot = slot.saturating_add(u64::from(report.daemon(owner) != Daemon::Unknown));
        }
    }
}

fn load_reading(proc: &std::path::Path, at: u64, pid: u32, start_ticks: u64) -> Option<GuardEvent> {
    if crate::process_tree::process_starttime_at(proc, pid) != Some(start_ticks) {
        return None;
    }
    let stat = std::fs::read_to_string(proc.join(pid.to_string()).join("stat")).ok()?;
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(11);
    let cpu_ticks = fields.next()?.parse::<u64>().ok()? + fields.next()?.parse::<u64>().ok()?;
    let status = std::fs::read_to_string(proc.join(pid.to_string()).join("status")).ok()?;
    let cpus_allowed = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?
        .trim()
        .to_owned();
    let cgroup = std::fs::read_to_string(proc.join(pid.to_string()).join("cgroup"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("0::").map(str::to_owned))
        .unwrap_or_default();
    // Test fixtures run their workers in no cgroup of their own; the fixture cgroup stands in for the one a live load has.
    #[cfg(test)]
    let cgroup = if cgroup
        .contains(crate::autotune::research::pressure_control::owned_load::load_cgroup::PREFIX)
    {
        cgroup
    } else {
        format!(
            "/fixture/{}0",
            crate::autotune::research::pressure_control::owned_load::load_cgroup::PREFIX
        )
    };
    Some(GuardEvent::Load {
        at,
        pid,
        start_ticks,
        cpu_ticks,
        cpus_allowed,
        cgroup,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        autotune::research::action_child::ChildTarget,
        integrations::exact::{Exact, ExactOwnerStates},
    };

    fn seen(clients: &[i64]) -> BTreeMap<String, u64> {
        let mut observer = ResidentObserver::default();
        observer.arm(
            ChildTarget {
                pid: stutter_core::ids::Pid::new(4_200_000),
                start_ticks: 1,
                uid: 1000,
            },
            Some(0),
            1_000,
        );
        for &clients in clients {
            observer.observe_owner_states(&ExactOwnerStates {
                gamemode_clients: Exact::Present(clients),
                scx_loader_scheduler: Exact::Absent,
                power_profile: Exact::Unreachable("no bus".into()),
            });
        }
        observer.freeze(1_100).remove(0).host_samples
    }

    #[test]
    fn a_pair_under_a_changed_owner_policy_is_not_one_comparison() {
        let idle = seen(&[0, 0]);
        assert_eq!(
            values(&idle).into_iter().collect::<Vec<_>>(),
            ["gamemode=0", "scx=absent"]
        );
        assert!(same_policy(&idle, &seen(&[0])));
        // Different between the attempts, or changing within one.
        assert!(!same_policy(&idle, &seen(&[1])));
        let flapping = seen(&[0, 1]);
        assert!(!same_policy(&flapping, &flapping));
        // One attempt told nothing where the other did.
        assert!(!same_policy(&idle, &seen(&[])));
    }
}
