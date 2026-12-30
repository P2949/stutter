use std::{collections::BTreeMap, time::Duration};

use super::model::*;
use crate::{
    actions::irq_affinity::IrqAffinityRisk,
    autotune::{
        controller::ControllerRuntimeState,
        observation::{
            ActiveAffinitySnapshot, ActiveConfigSnapshot, ActiveIrqSnapshot, ActiveTaskSnapshot,
            AutotuneObservation,
        },
        planning::candidate::CandidateAction,
        providers::{CandidateProvider, CandidateProviderInput},
        situation::SituationKind,
        system_context::SystemContextSnapshot,
    },
    daemon::{
        capabilities::DaemonCapabilities,
        health::SystemHealthSnapshot,
        policy::{ActionSource, DaemonMode},
    },
    daemon_policy::{DaemonPolicyBuildInput, build_daemon_policy},
    focus::FocusGroupKind,
    irq_attribution::IrqOwnerCache,
    irq_inspect::IrqLine,
    process_tree::TaskClass,
    system_inventory::SystemInventory,
};

#[test]
fn irq_provider_selects_hot_irq_from_structured_telemetry() {
    let provider = provider_without_procfs();
    let mut observation = observation();
    observation.objective_signals.irq_overlap_count = Some(2);
    observation.objective_signals.irq_worst_overlap_ns = Some(4_000_000);
    observation.objective_signals.irq_hot_irq = Some(146);
    observation.objective_signals.irq_hot_cpu = Some(2);
    observation.active_config_snapshot = Some(ActiveConfigSnapshot {
        irq: ActiveIrqSnapshot {
            per_irq: BTreeMap::from([(146, "4".to_owned())]),
        },
        ..ActiveConfigSnapshot::default()
    });

    let mut system_context = system_context();
    system_context.inventory.irq_default_smp_affinity = Some("f".to_owned());
    system_context.inventory.irq_lines = vec![IrqLine {
        irq: "146".to_owned(),
        counts_by_cpu: vec![10_000, 2, 20_000, 30_000],
        cpus: Vec::new(),
        total: 60_002,
        kind: "PCI-MSI".to_owned(),
        name: "amdgpu".to_owned(),
        raw: "146: 10000 2 20000 30000 PCI-MSI amdgpu".to_owned(),
    }];

    let proposals = provider.propose(&CandidateProviderInput {
        observation: &observation,
        daemon_policy: &policy(),
        capabilities: &observation.capabilities,
        system_health: &observation.system_health,
        system_context: &system_context,
        controller_state: &ControllerRuntimeState::default(),
        profiles: &[],
    });

    assert_eq!(proposals.len(), 1);
    let CandidateAction::IrqAffinity { plan } = &proposals[0].candidate else {
        panic!("expected irq affinity candidate");
    };
    assert_eq!(plan.action.irq, 146);
    assert_eq!(plan.action.device_hint, "amdgpu");
    assert_eq!(plan.action.smp_affinity, "2");
    assert!(proposals[0].confidence > 0.0);
}

#[test]
fn irq_provider_emits_no_proposal_when_structured_irq_evidence_is_missing() {
    let provider = provider_without_procfs();
    let observation = observation();
    let system_context = system_context();

    let proposals = provider.propose(&CandidateProviderInput {
        observation: &observation,
        daemon_policy: &policy(),
        capabilities: &observation.capabilities,
        system_health: &observation.system_health,
        system_context: &system_context,
        controller_state: &ControllerRuntimeState::default(),
        profiles: &[],
    });

    assert!(proposals.is_empty());
}

#[test]
fn irq_provider_emits_no_proposal_when_suggested_cpu_mask_is_unrepresentable() {
    let provider = provider_without_procfs();
    let mut observation = observation();
    observation.objective_signals.irq_overlap_count = Some(1);
    observation.objective_signals.irq_worst_overlap_ns = Some(4_000_000);
    observation.objective_signals.irq_hot_irq = Some(146);
    observation.objective_signals.irq_hot_cpu = Some(130);
    observation.active_config_snapshot = Some(ActiveConfigSnapshot {
        irq: ActiveIrqSnapshot {
            per_irq: BTreeMap::from([(146, "4".to_owned())]),
        },
        ..ActiveConfigSnapshot::default()
    });

    let mut system_context = system_context();
    system_context.inventory.irq_lines = vec![IrqLine {
        irq: "146".to_owned(),
        counts_by_cpu: Vec::new(),
        cpus: Vec::new(),
        total: 60_002,
        kind: "PCI-MSI".to_owned(),
        name: "amdgpu".to_owned(),
        raw: "146: PCI-MSI amdgpu".to_owned(),
    }];

    let proposals = provider.propose(&CandidateProviderInput {
        observation: &observation,
        daemon_policy: &policy(),
        capabilities: &observation.capabilities,
        system_health: &observation.system_health,
        system_context: &system_context,
        controller_state: &ControllerRuntimeState::default(),
        profiles: &[],
    });

    assert!(proposals.is_empty());
}

#[test]
fn irq_provider_avoids_audio_compositor_and_reserved_cpus() {
    let provider = provider_without_procfs();
    let mut observation = observation_with_irq_pressure();
    observation.active_tasks = vec![
        task(10, TaskClass::AudioRealtime),
        task(11, TaskClass::Compositor),
        task(12, TaskClass::KernelThread),
    ];
    observation.active_config_snapshot = Some(ActiveConfigSnapshot {
        affinity: ActiveAffinitySnapshot {
            per_tid: BTreeMap::from([
                (10, "1".to_owned()),
                (11, "2".to_owned()),
                (12, "3".to_owned()),
            ]),
        },
        irq: ActiveIrqSnapshot {
            per_irq: BTreeMap::from([(146, "4".to_owned())]),
        },
        ..ActiveConfigSnapshot::default()
    });

    let mut system_context = system_context_with_irq_line(vec![50, 1, 2, 3]);
    system_context.inventory.irq_default_smp_affinity = Some("f".to_owned());

    let proposals = provider.propose(&CandidateProviderInput {
        observation: &observation,
        daemon_policy: &policy(),
        capabilities: &observation.capabilities,
        system_health: &observation.system_health,
        system_context: &system_context,
        controller_state: &ControllerRuntimeState::default(),
        profiles: &[],
    });

    assert_eq!(proposals.len(), 1);
    let CandidateAction::IrqAffinity { plan } = &proposals[0].candidate else {
        panic!("expected irq affinity candidate");
    };
    assert_eq!(plan.action.smp_affinity, "1");
    assert!(plan.evidence[0].value.contains("audio_realtime_cpus={1}"));
    assert!(plan.evidence[0].value.contains("compositor_cpus={2}"));
    assert!(plan.evidence[0].value.contains("reserved_cpus={3}"));
}

#[test]
fn irq_provider_prefers_housekeeping_over_focused_workload_cpu() {
    let provider = provider_without_procfs();
    let mut observation = observation_with_irq_pressure();
    observation.active_tasks = vec![task(10, TaskClass::GameRenderThread)];
    observation.active_config_snapshot = Some(ActiveConfigSnapshot {
        affinity: ActiveAffinitySnapshot {
            per_tid: BTreeMap::from([(10, "1".to_owned())]),
        },
        irq: ActiveIrqSnapshot {
            per_irq: BTreeMap::from([(146, "1".to_owned())]),
        },
        ..ActiveConfigSnapshot::default()
    });

    let mut system_context = system_context_with_irq_line(vec![20, 1, 50, 10]);
    system_context.inventory.irq_default_smp_affinity = Some("f".to_owned());

    let proposals = provider.propose(&CandidateProviderInput {
        observation: &observation,
        daemon_policy: &policy(),
        capabilities: &observation.capabilities,
        system_health: &observation.system_health,
        system_context: &system_context,
        controller_state: &ControllerRuntimeState::default(),
        profiles: &[],
    });

    assert_eq!(proposals.len(), 1);
    let CandidateAction::IrqAffinity { plan } = &proposals[0].candidate else {
        panic!("expected irq affinity candidate");
    };
    assert_eq!(plan.action.smp_affinity, "8");
    assert!(plan.evidence[0].value.contains("selection=housekeeping"));
    assert!(plan.evidence[0].value.contains("focused_workload_cpus={1}"));
}

#[test]
fn irq_provider_rejects_when_only_candidate_cpu_is_protected() {
    let provider = provider_without_procfs();
    let mut observation = observation_with_irq_pressure();
    observation.objective_signals.irq_hot_cpu = Some(1);
    observation.active_tasks = vec![task(10, TaskClass::AudioRealtime)];
    observation.active_config_snapshot = Some(ActiveConfigSnapshot {
        affinity: ActiveAffinitySnapshot {
            per_tid: BTreeMap::from([(10, "0".to_owned())]),
        },
        irq: ActiveIrqSnapshot {
            per_irq: BTreeMap::from([(146, "2".to_owned())]),
        },
        ..ActiveConfigSnapshot::default()
    });

    let mut system_context = system_context_with_irq_line(vec![1, 2]);
    system_context.inventory.irq_default_smp_affinity = Some("1".to_owned());

    let proposals = provider.propose(&CandidateProviderInput {
        observation: &observation,
        daemon_policy: &policy(),
        capabilities: &observation.capabilities,
        system_health: &observation.system_health,
        system_context: &system_context,
        controller_state: &ControllerRuntimeState::default(),
        profiles: &[],
    });

    assert!(proposals.is_empty());
}

#[test]
fn irq_provider_does_not_propose_the_mask_already_in_place() {
    let mut observation = observation_with_irq_pressure();
    observation.active_config_snapshot = Some(ActiveConfigSnapshot {
        irq: ActiveIrqSnapshot {
            // The kernel's padded spelling of CPU 1 alone, which is the only allowed CPU.
            per_irq: BTreeMap::from([(146, "00000000,00000002".to_owned())]),
        },
        ..ActiveConfigSnapshot::default()
    });
    let mut system_context = system_context_with_irq_line(vec![20, 1]);
    system_context.inventory.irq_default_smp_affinity = Some("2".to_owned());

    let proposals = provider_without_procfs().propose(&CandidateProviderInput {
        observation: &observation,
        daemon_policy: &policy(),
        capabilities: &observation.capabilities,
        system_health: &observation.system_health,
        system_context: &system_context,
        controller_state: &ControllerRuntimeState::default(),
        profiles: &[],
    });

    assert!(proposals.is_empty());
}

fn observation_with_irq_pressure() -> AutotuneObservation {
    let mut observation = observation();
    observation.objective_signals.irq_overlap_count = Some(2);
    observation.objective_signals.irq_worst_overlap_ns = Some(4_000_000);
    observation.objective_signals.irq_hot_irq = Some(146);
    observation.objective_signals.irq_hot_cpu = Some(2);
    observation.active_config_snapshot = Some(ActiveConfigSnapshot {
        irq: ActiveIrqSnapshot {
            per_irq: BTreeMap::from([(146, "4".to_owned())]),
        },
        ..ActiveConfigSnapshot::default()
    });
    observation
}

fn system_context_with_irq_line(counts_by_cpu: Vec<u64>) -> SystemContextSnapshot {
    let mut system_context = system_context();
    system_context.inventory.irq_lines = vec![IrqLine {
        irq: "146".to_owned(),
        total: counts_by_cpu.iter().sum(),
        counts_by_cpu,
        cpus: Vec::new(),
        kind: "PCI-MSI".to_owned(),
        name: "amdgpu".to_owned(),
        raw: "146: PCI-MSI amdgpu".to_owned(),
    }];
    system_context
}

fn task(tid: u32, class: TaskClass) -> ActiveTaskSnapshot {
    ActiveTaskSnapshot {
        tid: tid.into(),
        process_pid: (tid).into(),
        comm: format!("task-{tid}"),
        class,
        process_starttime_ticks: Some(1000 + tid as u64),
        task_starttime_ticks: Some(2000 + tid as u64),
        cgroup_path: None,
    }
}

fn observation() -> AutotuneObservation {
    let mut observation = AutotuneObservation {
        target_present: true,
        target_root_pid: Some(1234),
        primary_situation: SituationKind::IrqPressure,
        focus_kind: Some(FocusGroupKind::Game),
        focus_confidence: 0.95,
        capabilities: DaemonCapabilities {
            irq_affinity_available: true,
            ..DaemonCapabilities::default()
        },
        system_health: SystemHealthSnapshot {
            ok_for_apply: true,
            ..SystemHealthSnapshot::default()
        },
        ..AutotuneObservation::default()
    };
    observation.refresh_situation_classification();
    observation.primary_situation = SituationKind::IrqPressure;
    observation
}

fn system_context() -> SystemContextSnapshot {
    SystemContextSnapshot {
        capabilities: DaemonCapabilities::default(),
        health: SystemHealthSnapshot::default(),
        inventory: SystemInventory {
            cpu_policies: Vec::new(),
            drm_devices: Vec::new(),
            irq_default_smp_affinity: None,
            irq_lines: Vec::new(),
            power_source: Default::default(),
            sched_ext_available: false,
            vm_knobs: Default::default(),
            inventory_hash: "irq-test".to_owned(),
        },
        active_config: Default::default(),
        sampled_at_unix_nanos: 10,
    }
}

fn policy() -> crate::daemon::DaemonPolicy {
    let config = crate::autotune::runtime::daemon_config_for_runtime_mode(
        DaemonMode::Suggest,
        ActionSource::AutotuneRuntime,
        Some(1234),
        None,
    );
    build_daemon_policy(DaemonPolicyBuildInput {
        config: &config,
        remote_context: None,
    })
}

fn overlap_in_evidence(total_ns: Option<u64>) -> String {
    let mut observation = observation_with_irq_pressure();
    // The single longest run alone would score 0.2; the hot IRQ's aggregate time is five times it.
    observation.objective_signals.irq_worst_overlap_ns = Some(1_000_000);
    observation.objective_signals.irq_hot_total_ns = total_ns;
    let mut system_context = system_context_with_irq_line(vec![10_000, 2, 20_000, 30_000]);
    system_context.inventory.irq_default_smp_affinity = Some("f".to_owned());
    let proposals = provider_without_procfs().propose(&CandidateProviderInput {
        observation: &observation,
        daemon_policy: &policy(),
        capabilities: &observation.capabilities,
        system_health: &observation.system_health,
        system_context: &system_context,
        controller_state: &ControllerRuntimeState::default(),
        profiles: &[],
    });
    let CandidateAction::IrqAffinity { plan } = &proposals[0].candidate else {
        panic!("expected irq affinity candidate");
    };
    plan.evidence[0].value.clone()
}

#[test]
fn the_overlap_score_uses_the_hot_irqs_aggregate_time_and_falls_back_to_the_longest_run() {
    assert!(overlap_in_evidence(Some(5_000_000)).contains("overlap_score=1.000"));
    assert!(overlap_in_evidence(None).contains("overlap_score=0.200"));
}

/// A PCI tree holding one device of `class` that owns IRQ 146.
fn pci_tree(class: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    add_pci_device(root.path(), "0000:01:00.0", class);
    root
}

fn add_pci_device(root: &std::path::Path, slot: &str, class: &str) {
    let device = root.join(slot);
    std::fs::create_dir_all(device.join("msi_irqs")).unwrap();
    std::fs::write(device.join("class"), class).unwrap();
    std::fs::write(device.join("msi_irqs/146"), "msi").unwrap();
}

fn proposed_risk(pci_root: &std::path::Path) -> IrqAffinityRisk {
    let provider = IrqAffinityProvider::new(
        IrqOwnerCache::new(pci_root.into(), Duration::ZERO),
        "/nonexistent".into(),
    );
    let observation = observation_with_irq_pressure();
    let mut system_context = system_context_with_irq_line(vec![10_000, 2, 20_000, 30_000]);
    system_context.inventory.irq_default_smp_affinity = Some("f".to_owned());
    let proposals = provider.propose(&CandidateProviderInput {
        observation: &observation,
        daemon_policy: &policy(),
        capabilities: &observation.capabilities,
        system_health: &observation.system_health,
        system_context: &system_context,
        controller_state: &ControllerRuntimeState::default(),
        profiles: &[],
    });
    let CandidateAction::IrqAffinity { plan } = &proposals[0].candidate else {
        panic!("expected irq affinity candidate");
    };
    plan.action.risk
}

#[test]
fn the_provider_raises_the_risk_by_what_owns_the_irq_not_by_its_name() {
    // Every line here is named "amdgpu"; only the PCI class differs.
    let display = proposed_risk(pci_tree("0x030000").path());
    assert_ne!(display, IrqAffinityRisk::HighRisk);
    assert_eq!(
        proposed_risk(pci_tree("0x010802").path()),
        IrqAffinityRisk::HighRisk
    );
}

#[test]
fn an_irq_the_provider_cannot_attribute_is_high_risk() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(proposed_risk(root.path()), IrqAffinityRisk::HighRisk);
    assert_eq!(
        proposed_risk(&root.path().join("unreadable-or-absent")),
        IrqAffinityRisk::HighRisk
    );
}

#[test]
fn the_device_scan_is_kept_until_it_expires() {
    let root = pci_tree("0x030000");
    let kept = IrqOwnerCache::new(root.path().into(), Duration::from_secs(3600));
    let rescanned = IrqOwnerCache::new(root.path().into(), Duration::ZERO);
    assert!(!kept.owner(146).is_storage_or_unknown());
    assert!(!rescanned.owner(146).is_storage_or_unknown());
    add_pci_device(root.path(), "0000:02:00.0", "0x010802");
    assert!(!kept.owner(146).is_storage_or_unknown());
    assert!(rescanned.owner(146).is_storage_or_unknown());
}

#[test]
fn an_offline_cpu_in_the_default_mask_is_never_the_target() {
    let provider = provider_without_procfs();
    let observation = observation_with_irq_pressure();
    // CPU 1 is offline: /proc/interrupts has columns for CPUs 0, 2 and 3 only.
    let mut system_context = system_context_with_irq_line(vec![30_000, 20_000, 2]);
    system_context.inventory.irq_lines[0].cpus = vec![0, 2, 3];
    system_context.inventory.irq_default_smp_affinity = Some("f".to_owned());
    let proposals = provider.propose(&CandidateProviderInput {
        observation: &observation,
        daemon_policy: &policy(),
        capabilities: &observation.capabilities,
        system_health: &observation.system_health,
        system_context: &system_context,
        controller_state: &ControllerRuntimeState::default(),
        profiles: &[],
    });
    let CandidateAction::IrqAffinity { plan } = &proposals[0].candidate else {
        panic!("expected irq affinity candidate");
    };
    // The quietest column is the third one, which is CPU 3; read as a CPU number it would be CPU 2.
    assert_eq!(plan.action.smp_affinity, "8");
}

/// A provider that reads no interrupt's state from the machine the tests run on.
fn provider_without_procfs() -> IrqAffinityProvider {
    IrqAffinityProvider::new(IrqOwnerCache::default(), "/nonexistent".into())
}

/// What the provider proposes for the hot IRQ 146, named `name`, whose effective affinity reads `effective`.
fn proposals_for(
    name: &str,
    effective: Option<&str>,
) -> Vec<crate::autotune::providers::CandidateProposal> {
    let irq_root = tempfile::tempdir().unwrap();
    if let Some(effective) = effective {
        let irq = irq_root.path().join("146");
        std::fs::create_dir(&irq).unwrap();
        std::fs::write(irq.join("effective_affinity"), effective).unwrap();
    }
    let provider = IrqAffinityProvider::new(IrqOwnerCache::default(), irq_root.path().into());
    let observation = observation_with_irq_pressure();
    let mut system_context = system_context_with_irq_line(vec![10_000, 2, 20_000, 30_000]);
    system_context.inventory.irq_lines[0].name = name.to_owned();
    system_context.inventory.irq_default_smp_affinity = Some("f".to_owned());
    provider.propose(&CandidateProviderInput {
        observation: &observation,
        daemon_policy: &policy(),
        capabilities: &observation.capabilities,
        system_health: &observation.system_health,
        system_context: &system_context,
        controller_state: &ControllerRuntimeState::default(),
        profiles: &[],
    })
}

#[test]
fn a_queue_interrupt_the_kernel_manages_is_never_proposed() {
    for name in ["nvme0q1", "PCI-MSIX-0000:01:00.0 3-edge nvme12q3"] {
        assert_eq!(proposals_for(name, None).len(), 0, "{name}");
    }
    // The admin queue is not managed, and neither is a device merely named alike.
    for name in ["nvme0q0", "nvmeq1", "amdgpu"] {
        assert_eq!(proposals_for(name, None).len(), 1, "{name}");
    }
}

#[test]
fn a_proposal_says_when_the_effective_mask_could_not_be_read() {
    let said = |effective| format!("{:?}", proposals_for("amdgpu", effective)[0].candidate);
    assert!(said(None).contains("effective affinity unknown"));
    assert!(!said(Some("00000001\n")).contains("effective affinity unknown"));
}

#[test]
fn an_interrupt_already_effective_on_the_target_is_not_proposed() {
    // CPU 1 is the quietest column, so mask 2 is the target.
    assert_eq!(proposals_for("amdgpu", Some("00000002\n")).len(), 0);
    assert_eq!(proposals_for("amdgpu", Some("00000001\n")).len(), 1);
}
