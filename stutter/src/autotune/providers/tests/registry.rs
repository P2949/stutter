use super::*;

#[test]
fn registry_includes_safe_and_suggest_first_provider_families() {
    let registry = CandidateProviderRegistry::default_for_policy(
        &policy_with_system_wide_suggestions(DaemonMode::Suggest),
    );
    let families = registry.families();

    assert!(families.contains(&"cpu_affinity_profile"));
    assert!(families.contains(&"nice"));
    assert!(families.contains(&"ionice"));
    assert!(families.contains(&"uclamp"));
    assert!(families.contains(&"cgroup_placement"));
    assert!(families.contains(&"irq_affinity"));
    assert!(families.contains(&"cpu_power"));
    assert!(families.contains(&"gpu_power"));
    assert!(families.contains(&"vm_knob"));
}

#[test]
fn registered_providers_expose_complete_policy_metadata() {
    let registry = CandidateProviderRegistry::default_for_policy(
        &policy_with_system_wide_suggestions(DaemonMode::Suggest),
    );

    for metadata in registry.metadata() {
        assert!(!metadata.family.is_empty());
        assert!(!metadata.description.trim().is_empty());
        assert_ne!(
            metadata.rollback_requirement,
            RollbackRequirement::Unavailable
        );
        assert!(
            !metadata.capability_requirements.is_empty(),
            "{} must document capability requirements",
            metadata.family
        );
        assert_ne!(
            metadata.conflict_group,
            ActionConflictGroup::None,
            "{} must declare a conflict group",
            metadata.family
        );
        assert!(!metadata.cooldown_key.is_empty());
        assert!(
            !metadata.policy_coverage.is_empty(),
            "{} must document policy gates",
            metadata.family
        );

        match metadata.safety_class {
            SafetyClass::ReversibleLowRisk
            | SafetyClass::ReversibleMediumRisk
            | SafetyClass::HighRisk => {}
            SafetyClass::ObserveOnly => {
                panic!(
                    "{} is an action provider and must not be observe-only",
                    metadata.family
                )
            }
        }

        match metadata.required_mode {
            DaemonMode::Suggest | DaemonMode::ApplyLowRisk | DaemonMode::ApplyMediumRisk => {}
            DaemonMode::Observe | DaemonMode::ApplyHighRisk => {
                panic!(
                    "{} must declare suggest/apply-low/apply-medium as its required mode",
                    metadata.family
                )
            }
        }
    }
}

/// PL-00: the registry is exactly this set of families for this policy. Adding or removing a provider has to change
/// this list on purpose; the boundary is that nothing outside it proposes an action.
#[test]
fn the_registry_is_exactly_the_documented_set_of_families() {
    let mut families = CandidateProviderRegistry::default_for_policy(
        &policy_with_system_wide_suggestions(DaemonMode::Suggest),
    )
    .families();
    families.sort_unstable();
    let before = families.len();
    families.dedup();
    assert_eq!(before, families.len(), "a family is registered twice");
    assert_eq!(
        families,
        [
            "cgroup_placement",
            "cpu_affinity_profile",
            "cpu_power",
            "gpu_power",
            "ionice",
            "irq_affinity",
            "nice",
            "uclamp",
            "vm_knob",
        ]
    );
}

/// PL-12: the apply-low-risk registry carries only the affinity provider, so no manual-only provider is asked every
/// tick on the apply path, while Suggest keeps the wider set it offers by hand.
#[test]
fn the_apply_low_risk_registry_does_not_carry_the_manual_only_providers_suggest_offers() {
    let families = |mode| {
        let mut families = CandidateProviderRegistry::default_for_policy(&policy(mode)).families();
        families.sort_unstable();
        families
    };
    let apply = families(DaemonMode::ApplyLowRisk);
    for manual_only in ["irq_affinity", "cpu_power", "gpu_power", "vm_knob"] {
        assert!(!apply.contains(&manual_only), "{manual_only}");
    }
    assert_eq!(apply, ["cpu_affinity_profile"]);
    let suggest = families(DaemonMode::Suggest);
    for family in ["nice", "ionice", "uclamp", "cgroup_placement"] {
        assert!(suggest.contains(&family), "{family}");
    }
}

/// PL-12: the families medium-risk apply adds for system knobs are not manual-only providers: each has an operation
/// that may be applied, so asking them on the apply path is not wasted on records nothing can act on.
#[test]
fn every_system_family_under_medium_risk_apply_has_an_operation_that_is_not_manual_only() {
    use crate::autotune::operation::MutationOperationKind as Op;
    let mut config = crate::autotune::runtime::daemon_config_for_runtime_mode(
        DaemonMode::ApplyMediumRisk,
        ActionSource::AutotuneRuntime,
        Some(1234),
        None,
    );
    config.autotune.allow_medium_risk_apply = true;
    let medium = build_daemon_policy(DaemonPolicyBuildInput {
        config: &config,
        remote_context: None,
    });
    let families = CandidateProviderRegistry::default_for_policy(&medium).families();
    for (family, operation) in [
        ("irq_affinity", Op::IrqKnownDevice),
        ("cpu_power", Op::CpuPowerEpp),
        ("gpu_power", Op::GpuPowerProfile),
        ("vm_knob", Op::VmSwappiness),
    ] {
        assert!(families.contains(&family), "{family}");
        assert!(!operation.is_manual_only(), "{operation:?}");
    }
}
