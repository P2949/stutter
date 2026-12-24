//! Eligibility planner tests extracted from `autotune::planner`.
//!
//! Owns explicit workload/action eligibility tests outside the JSON golden fixture runner.
//! Does not own shared fixtures or production planner behavior.

#[cfg(test)]
mod tests {
    use super::super::{
        super::{CandidateDenyReason, CandidatePlanner, PlannerInput},
        support::*,
    };

    #[test]
    fn recording_situation_blocks_game_only_cpu_affinity_candidate() {
        let policy = policy(DaemonMode::Suggest);
        let mut registry = CandidateProviderRegistry::default();
        registry.register(Box::new(StaticProvider {
            candidate: cpu_affinity_candidate("game-main"),
        }));
        let planner = CandidatePlanner::new(registry);
        let mut observation = observation();
        observation.primary_situation = SituationKind::Recording;
        observation.focus_kind = Some(FocusGroupKind::Recording);
        observation.refresh_situation_classification();

        let result = planner.plan(PlannerInput {
            observation: &observation,
            daemon_policy: &policy,
            capabilities: &observation.capabilities,
            system_health: &observation.system_health,
            controller_state: &ControllerRuntimeState::default(),
            active_profile_state: None,
            workload_policy: &WorkloadPolicyMatrix::default_rules(),
            profiles: &[],
        });

        assert!(
            result.evaluations[0]
                .deny_reasons
                .contains(&CandidateDenyReason::WorkloadPolicyBlocked)
        );
    }

    #[test]
    fn game_cpu_affinity_profile_judged_by_the_composite_score_is_denied_autonomously() {
        let evaluation = evaluate_static_candidate(
            DaemonMode::ApplyLowRisk,
            SituationKind::GameCpuSchedulerPressure,
            FocusGroupKind::Game,
            cpu_affinity_candidate("game-main"),
        );

        assert!(!evaluation.eligible);
        assert!(
            evaluation
                .deny_reasons
                .contains(&CandidateDenyReason::ObjectiveNotSupported)
        );
        assert!(
            !evaluation
                .deny_reasons
                .contains(&CandidateDenyReason::NotAutonomousForWorkload)
        );
    }

    #[test]
    fn game_cpu_affinity_profile_is_apply_low_risk_eligible_under_an_exact_validation_override() {
        let candidate = cpu_affinity_candidate_for(
            "game-main",
            crate::autotune::objective::ObjectiveKind::GameRunnableLatency,
        );
        let state = ControllerRuntimeState {
            validation_override: Some(crate::autotune::autonomous_support::ValidationOverride {
                operation: candidate.operation_kind(),
                objective: candidate.objective(),
                campaign_id: "test-campaign".to_owned(),
            }),
            ..ControllerRuntimeState::default()
        };
        let policy = policy(DaemonMode::ApplyLowRisk);
        let mut observation = observation_for_situation(
            SituationKind::GameCpuSchedulerPressure,
            FocusGroupKind::Game,
        );
        crate::autotune::objective::runnable_signal::complete_runnable_population_for_tests(
            &mut observation.objective_signals,
        );
        enable_capability_for_candidate(&mut observation, &candidate);
        let evaluation = evaluate_candidate_with_runner(
            &policy,
            &observation,
            &observation.capabilities,
            &state,
            candidate,
            1.0,
            &mut CountingDryRunner::default(),
        );

        assert!(
            evaluation.eligible,
            "expected cpu_affinity_profile to remain apply-low-risk eligible; deny_reasons={:?} deny_messages={:?}",
            evaluation.deny_reasons, evaluation.deny_messages
        );
        assert!(
            !evaluation
                .deny_reasons
                .contains(&CandidateDenyReason::NotAutonomousForWorkload)
        );
    }

    /// X-01: a validation override waives product maturity only. The host capability and the daemon policy still decide.
    #[test]
    fn a_validation_override_still_needs_the_host_capability_and_the_policy() {
        // uclamp is a capability-gated operation; affinity needs none.
        let candidate = uclamp_candidate("game-main");
        let state = ControllerRuntimeState {
            validation_override: Some(crate::autotune::autonomous_support::ValidationOverride {
                operation: candidate.operation_kind(),
                objective: candidate.objective(),
                campaign_id: "test-campaign".to_owned(),
            }),
            ..ControllerRuntimeState::default()
        };
        let evaluate = |mode, capable: bool| {
            let mut observation = observation_for_situation(
                SituationKind::GameCpuSchedulerPressure,
                FocusGroupKind::Game,
            );
            crate::autotune::objective::runnable_signal::complete_runnable_population_for_tests(
                &mut observation.objective_signals,
            );
            if capable {
                enable_capability_for_candidate(&mut observation, &candidate);
            }
            evaluate_candidate_with_runner(
                &policy(mode),
                &observation,
                &observation.capabilities,
                &state,
                candidate.clone(),
                1.0,
                &mut CountingDryRunner::default(),
            )
        };
        let lacks = |evaluation: &crate::autotune::planner::CandidateEvaluation| {
            evaluation
                .deny_reasons
                .contains(&CandidateDenyReason::CapabilityMissing)
        };
        assert!(lacks(&evaluate(DaemonMode::ApplyLowRisk, false)));
        assert!(!lacks(&evaluate(DaemonMode::ApplyLowRisk, true)));
        assert!(
            !evaluate(DaemonMode::Observe, true).eligible,
            "observe policy"
        );
    }

    #[test]
    fn an_experiment_waits_for_a_baseline_the_objective_can_decide_on() {
        let candidate = cpu_affinity_candidate_for(
            "game-main",
            crate::autotune::objective::ObjectiveKind::GameRunnableLatency,
        );
        let state = ControllerRuntimeState {
            validation_override: Some(crate::autotune::autonomous_support::ValidationOverride {
                operation: candidate.operation_kind(),
                objective: candidate.objective(),
                campaign_id: "test-campaign".to_owned(),
            }),
            ..ControllerRuntimeState::default()
        };
        let evaluate = |mode, populated: bool| {
            let policy = policy(mode);
            let mut observation = observation_for_situation(
                SituationKind::GameCpuSchedulerPressure,
                FocusGroupKind::Game,
            );
            enable_capability_for_candidate(&mut observation, &candidate);
            if populated {
                crate::autotune::objective::runnable_signal::complete_runnable_population_for_tests(
                    &mut observation.objective_signals,
                );
            }
            evaluate_candidate_with_runner(
                &policy,
                &observation,
                &observation.capabilities,
                &state,
                candidate.clone(),
                1.0,
                &mut CountingDryRunner::default(),
            )
        };
        let waiting = evaluate(DaemonMode::ApplyLowRisk, false);
        assert!(!waiting.eligible);
        assert!(
            waiting
                .deny_reasons
                .contains(&CandidateDenyReason::ObjectiveSignalMissing)
        );
        assert!(evaluate(DaemonMode::ApplyLowRisk, true).eligible);
        // A suggestion needs no baseline.
        assert!(
            !evaluate(DaemonMode::Suggest, false)
                .deny_reasons
                .contains(&CandidateDenyReason::ObjectiveSignalMissing)
        );
    }

    #[test]
    fn game_uclamp_is_suggest_eligible_but_not_autonomous_for_apply() {
        let candidate = uclamp_candidate("game-uclamp");
        let suggest = evaluate_static_candidate(
            DaemonMode::Suggest,
            SituationKind::GameCpuSchedulerPressure,
            FocusGroupKind::Game,
            candidate.clone(),
        );

        assert!(
            suggest.eligible,
            "expected game uclamp to remain suggest eligible; deny_reasons={:?} deny_messages={:?}",
            suggest.deny_reasons, suggest.deny_messages
        );

        let apply = evaluate_static_candidate(
            DaemonMode::ApplyMediumRisk,
            SituationKind::GameCpuSchedulerPressure,
            FocusGroupKind::Game,
            candidate,
        );

        assert_autonomous_denial_mentions_context(
            &apply,
            SituationKind::GameCpuSchedulerPressure,
            "uclamp",
        );
    }

    #[test]
    fn compile_nice_is_suggest_eligible_but_not_autonomous_for_apply() {
        let candidate = nice_candidate();
        let suggest = evaluate_static_candidate(
            DaemonMode::Suggest,
            SituationKind::CompileCpuBound,
            FocusGroupKind::Compile,
            candidate.clone(),
        );

        assert!(
            suggest.eligible,
            "expected compile nice candidate to remain suggest eligible; deny_reasons={:?} deny_messages={:?}",
            suggest.deny_reasons, suggest.deny_messages
        );

        let apply = evaluate_static_candidate(
            DaemonMode::ApplyMediumRisk,
            SituationKind::CompileCpuBound,
            FocusGroupKind::Compile,
            candidate,
        );

        assert_autonomous_denial_mentions_context(&apply, SituationKind::CompileCpuBound, "nice");
    }

    #[test]
    fn unknown_active_config_denies_candidate_instead_of_passing_as_match() {
        let policy = policy(DaemonMode::Suggest);
        let mut observation =
            observation_for_situation(SituationKind::CompileCpuBound, FocusGroupKind::Compile);
        observation.active_config_snapshot = Some(ActiveConfigSnapshot::default());
        let mut dry_runner = CountingDryRunner::default();

        let evaluation = evaluate_candidate_with_runner(
            &policy,
            &observation,
            &observation.capabilities,
            &ControllerRuntimeState::default(),
            nice_candidate(),
            1.0,
            &mut dry_runner,
        );

        assert!(!evaluation.eligible);
        assert!(
            evaluation
                .deny_reasons
                .contains(&CandidateDenyReason::ActiveConfigUnknown)
        );
        assert!(evaluation.deny_messages.iter().any(|message| {
            message.contains("candidate active configuration is unknown")
                && message.contains("active nice value missing")
        }));
        assert_eq!(dry_runner.calls, 0);
    }

    #[test]
    fn active_experiment_with_unknown_config_is_reported_degraded() {
        let policy = policy(DaemonMode::Suggest);
        let mut observation =
            observation_for_situation(SituationKind::CompileCpuBound, FocusGroupKind::Compile);
        observation.active_config_snapshot = Some(ActiveConfigSnapshot::default());
        let controller_state = ControllerRuntimeState {
            active_experiment: Some(ActiveExperiment {
                baseline_signals: Default::default(),
                experiment_id: ExperimentId::new("unknown-active-config"),
                candidate: nice_candidate(),
                baseline_score: window_score(1_000),
            }),
            ..ControllerRuntimeState::default()
        };
        let mut dry_runner = CountingDryRunner::default();

        let evaluation = evaluate_candidate_with_runner(
            &policy,
            &observation,
            &observation.capabilities,
            &controller_state,
            nice_candidate(),
            1.0,
            &mut dry_runner,
        );

        assert!(!evaluation.eligible);
        assert!(
            evaluation
                .deny_reasons
                .contains(&CandidateDenyReason::ActiveConfigUnknown)
        );
        assert!(evaluation.deny_messages.iter().any(|message| {
            message.contains("active experiment configuration is unknown")
                && message.contains("active nice value missing")
        }));
    }

    #[test]
    fn planner_summary_includes_active_config_unknown_reason() {
        let policy = policy(DaemonMode::Suggest);
        let mut registry = CandidateProviderRegistry::default();
        registry.register(Box::new(StaticProvider {
            candidate: nice_candidate(),
        }));
        let planner = CandidatePlanner::new(registry);
        let mut observation =
            observation_for_situation(SituationKind::CompileCpuBound, FocusGroupKind::Compile);
        observation.active_config_snapshot = Some(ActiveConfigSnapshot::default());

        let result = planner.plan(PlannerInput {
            observation: &observation,
            daemon_policy: &policy,
            capabilities: &observation.capabilities,
            system_health: &observation.system_health,
            controller_state: &ControllerRuntimeState::default(),
            active_profile_state: None,
            workload_policy: &WorkloadPolicyMatrix::default_rules(),
            profiles: &[],
        });
        let summary = result.summary();

        assert!(summary.grouped_denials.iter().any(|denial| denial.reason
            == CandidateDenyReason::ActiveConfigUnknown
            && denial.reason_code == "active_config_unknown"
            && denial.count == 1));
        assert!(summary.top_denied_candidates.iter().any(|candidate| {
            candidate
                .deny_reasons
                .contains(&CandidateDenyReason::ActiveConfigUnknown)
                && candidate
                    .deny_messages
                    .iter()
                    .any(|message| message.contains("active nice value missing"))
        }));
    }

    #[test]
    fn empty_autonomous_families_block_browser_recording_irq_and_io_apply() {
        let cases = vec![
            (
                "browser nice",
                SituationKind::BrowserCpuPressure,
                FocusGroupKind::Browser,
                nice_candidate(),
            ),
            (
                "recording uclamp",
                SituationKind::Recording,
                FocusGroupKind::Recording,
                uclamp_candidate("recording-uclamp"),
            ),
            (
                "io ionice",
                SituationKind::IoPressure,
                FocusGroupKind::Desktop,
                ioprio_candidate("io-ionice"),
            ),
        ];

        for (label, situation, focus_kind, candidate) in cases {
            let action_kind = candidate.action_kind();
            let suggest_policy = policy(DaemonMode::Suggest);
            let suggest = evaluate_static_candidate_with_policy(
                &suggest_policy,
                situation,
                focus_kind,
                candidate.clone(),
                1.0,
            );

            if candidate.is_high_risk_system_adjacent() {
                assert!(!suggest.eligible);
                assert!(
                    suggest
                        .deny_reasons
                        .contains(&CandidateDenyReason::ManualOnlyHighRisk)
                );
            } else {
                assert!(
                    suggest.eligible,
                    "expected {label} to remain suggest eligible; deny_reasons={:?} deny_messages={:?}",
                    suggest.deny_reasons, suggest.deny_messages
                );
            }

            let apply = evaluate_static_candidate(
                DaemonMode::ApplyMediumRisk,
                situation,
                focus_kind,
                candidate,
            );

            assert_autonomous_denial_mentions_context(&apply, situation, action_kind);
        }
    }

    #[test]
    fn browser_foreground_blocks_compile_throughput_optimization() {
        let policy = suggest_policy_with_compile_cgroup();
        let mut registry = CandidateProviderRegistry::default();
        registry.register(Box::new(StaticProvider {
            candidate: cgroup_candidate("/user.slice/stutter-compile.slice"),
        }));
        let planner = CandidatePlanner::new(registry);
        let mut observation = observation();
        observation.primary_situation = SituationKind::BrowserFocused;
        observation.focus_kind = Some(FocusGroupKind::Browser);
        observation.refresh_situation_classification();
        let mut capabilities = observation.capabilities.clone();
        capabilities.cgroup_v2_available = true;

        let result = planner.plan(PlannerInput {
            observation: &observation,
            daemon_policy: &policy,
            capabilities: &capabilities,
            system_health: &observation.system_health,
            controller_state: &ControllerRuntimeState::default(),
            active_profile_state: None,
            workload_policy: &WorkloadPolicyMatrix::default_rules(),
            profiles: &[],
        });

        assert!(
            result.evaluations[0]
                .deny_reasons
                .contains(&CandidateDenyReason::WorkloadPolicyBlocked)
        );
        assert!(
            result.evaluations[0]
                .deny_reasons
                .contains(&CandidateDenyReason::ObjectiveNotAllowedForWorkload)
        );
    }

    #[test]
    fn any_provider_refusal_is_one_typed_denial_whatever_it_says() {
        let policy = policy(DaemonMode::Suggest);
        let mut observation = observation_for_situation(
            SituationKind::GameCpuSchedulerPressure,
            FocusGroupKind::Game,
        );
        let candidate = cpu_affinity_candidate("refused");
        enable_capability_for_candidate(&mut observation, &candidate);
        for reason in ["target_snapshot_missing: none", "something else entirely"] {
            let mut proposal = proposal_for_candidate(candidate.clone(), 1.0);
            proposal.deny_reasons = vec![reason.to_owned()];
            let mut dry_runner = CountingDryRunner::default();
            let evaluations = super::super::super::evaluate_proposals_with_runner(
                PlannerInput {
                    observation: &observation,
                    daemon_policy: &policy,
                    capabilities: &observation.capabilities,
                    system_health: &observation.system_health,
                    controller_state: &ControllerRuntimeState::default(),
                    active_profile_state: None,
                    workload_policy: &WorkloadPolicyMatrix::default_rules(),
                    profiles: &[],
                },
                vec![proposal],
                &mut dry_runner,
            );
            let evaluation = &evaluations[0];
            assert!(!evaluation.eligible, "{reason}");
            assert_eq!(dry_runner.calls, 0);
            let typed = evaluation
                .deny_reasons
                .iter()
                .filter(|denied| **denied == CandidateDenyReason::TargetSnapshotMissing)
                .count();
            assert_eq!(typed, 1, "{reason}: {:?}", evaluation.deny_reasons);
        }
    }
}
