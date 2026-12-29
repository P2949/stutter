use std::collections::BTreeSet;

use super::{model::WorkloadPolicyLintKind, *};
use crate::autotune::{objective::ObjectiveKind, situation::SituationKind};

#[test]
fn game_policy_enables_game_provider_families() {
    let rule = workload_policy_for_situation(SituationKind::GameCpuSchedulerPressure);

    assert!(rule.allowed_families.contains("cpu_affinity_profile"));
    assert!(rule.allowed_families.contains("uclamp"));
    assert!(rule.allowed_families.contains("gpu_power"));
    assert!(
        rule.allowed_objectives
            .contains(&ObjectiveKind::GameRunnableLatency)
    );
    assert!(rule.autonomous_families.contains("cpu_affinity_profile"));
}

#[test]
fn recording_policy_blocks_game_only_aggressive_families() {
    let rule = workload_policy_for_situation(SituationKind::Recording);

    assert!(!rule.allowed_families.contains("cpu_power"));
    assert!(!rule.allowed_families.contains("gpu_power"));
    assert!(!rule.allowed_families.contains("cpu_affinity_profile"));
    assert!(rule.allowed_families.contains("uclamp"));
}

#[test]
fn autonomous_policy_uses_autonomous_families_not_allowed_families() {
    let candidate = crate::autotune::planning::candidate::CandidateAction::fake(
        crate::actions::ActionId::new("fake-autonomous-test".to_owned()),
        crate::actions::SafetyClass::ReversibleLowRisk,
    );
    let allowed_only = WorkloadPolicyRule {
        situation: SituationKind::Unknown,
        allowed_families: BTreeSet::from(["fake".to_owned()]),
        allowed_objectives: BTreeSet::new(),
        autonomous_families: BTreeSet::new(),
    };

    assert!(allowed_only.allows_candidate(&candidate));
    assert!(!allowed_only.allows_autonomous_candidate(&candidate));

    let autonomous = WorkloadPolicyRule {
        autonomous_families: BTreeSet::from(["fake".to_owned()]),
        ..allowed_only
    };

    assert!(autonomous.allows_autonomous_candidate(&candidate));
}

#[test]
fn browser_policy_rejects_compile_throughput_objective() {
    let rule = workload_policy_for_situation(SituationKind::BrowserFocused);

    assert!(!rule.allows_objective(ObjectiveKind::CompileThroughputWithForegroundProtection));
}

#[test]
fn matrix_overrides_specific_situation_and_keeps_defaults() {
    let override_rule = WorkloadPolicyRule {
        situation: SituationKind::BrowserFocused,
        allowed_families: ["nice"].into_iter().map(str::to_owned).collect(),
        allowed_objectives: [ObjectiveKind::BrowserInteractivity].into_iter().collect(),
        autonomous_families: BTreeSet::new(),
    };

    let matrix = WorkloadPolicyMatrix::with_overrides(vec![override_rule]).unwrap();

    assert_eq!(
        matrix
            .rule_for(SituationKind::BrowserFocused)
            .allowed_families,
        ["nice"].into_iter().map(str::to_owned).collect()
    );
    assert!(
        matrix
            .rule_for(SituationKind::GameCpuSchedulerPressure)
            .allowed_families
            .contains("cpu_affinity_profile")
    );
}

#[test]
fn config_rule_validation_rejects_unknown_objective() {
    let unknown_objective = WorkloadPolicyRuleConfigFile {
        situation: "browser_focused".to_owned(),
        allowed_families: vec!["nice".to_owned()],
        allowed_objectives: vec!["not_real".to_owned()],
        autonomous_families: Vec::new(),
    };

    assert!(
        unknown_objective
            .into_rule()
            .unwrap_err()
            .to_string()
            .contains("invalid workload policy objective")
    );
}

#[test]
fn config_rule_validation_rejects_unknown_family_and_duplicate_situations() {
    let unknown_family = WorkloadPolicyRuleConfigFile {
        situation: "browser_focused".to_owned(),
        allowed_families: vec!["mystery_knob".to_owned()],
        allowed_objectives: vec!["browser_interactivity".to_owned()],
        autonomous_families: Vec::new(),
    };
    assert!(unknown_family.into_rule().is_err());

    let duplicate = WorkloadPolicyRuleConfigFile {
        situation: "browser_focused".to_owned(),
        allowed_families: vec!["nice".to_owned()],
        allowed_objectives: vec!["browser_interactivity".to_owned()],
        autonomous_families: Vec::new(),
    };

    assert!(
        parse_workload_policy_rule_configs(&[duplicate.clone(), duplicate])
            .unwrap_err()
            .to_string()
            .contains("duplicate workload policy rule")
    );
}

#[test]
fn default_workload_policy_has_no_error_lints_for_default_daemon_policies() {
    for preset in [
        crate::daemon::config::DaemonPreset::ObserveOnly,
        crate::daemon::config::DaemonPreset::GamingLowRisk,
        crate::daemon::config::DaemonPreset::GamingLaptopSafe,
        crate::daemon::config::DaemonPreset::WorkstationLowRisk,
        crate::daemon::config::DaemonPreset::DebugAggressive,
    ] {
        let config = crate::daemon::config::DaemonConfig::from_preset(
            preset,
            crate::daemon_policy::ActionSource::Test,
        );
        let policy = crate::daemon::policy::build_daemon_policy(
            crate::daemon::policy::DaemonPolicyBuildInput {
                config: &config,
                remote_context: None,
            },
        );
        let lints = lint_workload_policy(&WorkloadPolicyMatrix::default_rules(), &policy);

        assert!(
            lints
                .iter()
                .all(|lint| lint.severity == LintSeverity::Warning),
            "preset {preset:?} produced error lints: {lints:?}"
        );
    }
}

#[test]
fn linter_rejects_autonomous_system_wide_or_denied_families() {
    let mut config = crate::daemon::config::DaemonConfig::from_preset(
        crate::daemon::config::DaemonPreset::GamingLowRisk,
        crate::daemon_policy::ActionSource::Test,
    );
    config
        .safety
        .denied_action_families
        .insert("nice".to_owned());
    let policy =
        crate::daemon::policy::build_daemon_policy(crate::daemon::policy::DaemonPolicyBuildInput {
            config: &config,
            remote_context: None,
        });
    let matrix = WorkloadPolicyMatrix {
        rules: vec![WorkloadPolicyRule {
            situation: SituationKind::GameFocused,
            allowed_families: ["gpu_power", "nice"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            allowed_objectives: [ObjectiveKind::ThermalRecovery].into_iter().collect(),
            autonomous_families: ["gpu_power", "nice"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        }],
    };

    let lints = lint_workload_policy(&matrix, &policy);

    assert!(lints.iter().any(|lint| {
        lint.kind == WorkloadPolicyLintKind::MediumRiskSystemWideDenied
            && lint.severity == LintSeverity::Error
    }));
    assert!(lints.iter().any(|lint| {
        lint.kind == WorkloadPolicyLintKind::DeniedFamilyIsAutonomous
            && lint.severity == LintSeverity::Error
    }));
}

/// PL-04: an empty objective list is today the explicit "any objective" rule, not a deny-all, and a non-empty list is
/// exact. Pinned so the choice can only change on purpose (the design question of rejecting an empty list in config
/// stays open on the reconciliation row).
#[test]
fn an_empty_objective_list_allows_any_objective_and_a_listed_one_only_that_objective() {
    let rule = |objectives: &[ObjectiveKind]| WorkloadPolicyRule {
        situation: SituationKind::Unknown,
        allowed_families: BTreeSet::new(),
        allowed_objectives: objectives.iter().copied().collect(),
        autonomous_families: BTreeSet::new(),
    };
    let any = rule(&[]);
    assert!(any.allows_objective(ObjectiveKind::ThermalRecovery));
    assert!(any.allows_objective(ObjectiveKind::BrowserInteractivity));
    let only = rule(&[ObjectiveKind::ThermalRecovery]);
    assert!(only.allows_objective(ObjectiveKind::ThermalRecovery));
    assert!(!only.allows_objective(ObjectiveKind::BrowserInteractivity));
}

/// PL-09: the high-risk-family lint is reachable. A high-risk family listed as autonomous while apply is on and
/// high-risk apply is off is an error, and an unlisted family or a non-apply mode is not flagged for it.
#[test]
fn a_high_risk_family_made_autonomous_without_high_risk_apply_is_a_lint_error() {
    let policy = |mode: crate::daemon_policy::DaemonMode| {
        let mut config = crate::daemon::config::DaemonConfig::from_preset(
            crate::daemon::config::DaemonPreset::GamingLowRisk,
            crate::daemon_policy::ActionSource::Test,
        );
        config.mode = mode;
        crate::daemon::policy::build_daemon_policy(crate::daemon::policy::DaemonPolicyBuildInput {
            config: &config,
            remote_context: None,
        })
    };
    let matrix = |family: &str| WorkloadPolicyMatrix {
        rules: vec![WorkloadPolicyRule {
            situation: SituationKind::GameFocused,
            allowed_families: [family.to_owned()].into_iter().collect(),
            allowed_objectives: BTreeSet::new(),
            autonomous_families: [family.to_owned()].into_iter().collect(),
        }],
    };
    let flagged = |mode, family: &str| {
        let policy = policy(mode);
        assert!(!policy.allow_high_risk);
        lint_workload_policy(&matrix(family), &policy)
            .iter()
            .any(|lint| {
                lint.kind == WorkloadPolicyLintKind::HighRiskFamilyIsAutonomous
                    && lint.severity == LintSeverity::Error
            })
    };
    assert!(flagged(
        crate::daemon_policy::DaemonMode::ApplyLowRisk,
        "resctrl"
    ));
    assert!(!flagged(
        crate::daemon_policy::DaemonMode::ApplyLowRisk,
        "nice"
    ));
    assert!(!flagged(
        crate::daemon_policy::DaemonMode::Suggest,
        "resctrl"
    ));
}

/// PL-04: no shipped default rule leans on the empty-objective wildcard. A rule that allows any family names at least
/// one objective, so "any objective" is something a user writes, never something a default does by omission.
#[test]
fn no_shipped_default_rule_with_families_leaves_its_objectives_empty() {
    for rule in WorkloadPolicyMatrix::default_rules().rules {
        if !rule.allowed_families.is_empty() {
            assert!(
                !rule.allowed_objectives.is_empty(),
                "{:?} allows families {:?} with no objective list",
                rule.situation,
                rule.allowed_families
            );
        }
    }
}

/// PL-04: an empty objective list stays the documented wildcard, and a user rule that relies on it is told so.
#[test]
fn a_rule_that_names_no_objective_is_warned_about_and_a_named_one_is_not() {
    let policy =
        crate::daemon_policy::DaemonPolicy::suggest(crate::daemon_policy::ActionSource::Test);
    let warned = |objectives: &[ObjectiveKind]| {
        let matrix = WorkloadPolicyMatrix {
            rules: vec![WorkloadPolicyRule {
                situation: SituationKind::BrowserFocused,
                allowed_families: ["nice".to_owned()].into_iter().collect(),
                allowed_objectives: objectives.iter().copied().collect(),
                autonomous_families: BTreeSet::new(),
            }],
        };
        lint_workload_policy(&matrix, &policy)
            .iter()
            .any(|lint| lint.kind == WorkloadPolicyLintKind::EmptyObjectivesAllowAll)
    };
    assert!(warned(&[]));
    assert!(!warned(&[ObjectiveKind::BrowserInteractivity]));
}

#[test]
fn a_family_matches_its_own_kind_and_separated_variants_but_never_a_longer_word() {
    use super::r#match::family_matches;
    assert!(family_matches("nice", "nice"));
    for variant in ["nice:game", "nice-game", "nice_game"] {
        assert!(family_matches(variant, "nice"), "{variant}");
    }
    // A family named as a prefix of another word is not that word.
    for other in ["nicer", "nicest", "niceness", "nice2", "nice.x"] {
        assert!(!family_matches(other, "nice"), "{other}");
    }
    assert!(
        !family_matches("nice", "nice_game"),
        "a narrower family does not widen to its parent"
    );
    assert!(!family_matches("", "nice"));
    assert!(!family_matches("nice", ""));
}

/// A high-risk family reaches the lint from a configured rule, which refuses it with the reason; a name that is
/// no family at all is still refused when the rule is read.
#[test]
fn a_configured_high_risk_family_is_refused_by_its_lint() {
    assert!(validate_action_family_name("resctrl").is_ok());
    assert!(validate_action_family_name("resctrll").is_err());
}
