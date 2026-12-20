//! Follow-up policy denial tests extracted to keep planner test modules focused.

#[cfg(test)]
mod tests {
    use super::super::{
        super::{CandidateDenyReason, CandidatePlanner, PlannerInput},
        support::*,
    };

    #[test]
    fn observe_mode_returns_no_suggestions() {
        let policy = policy(DaemonMode::Observe);
        let planner = CandidatePlanner::default_for_policy(&policy);
        let observation = observation();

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

        assert!(result.selected.is_none());
        assert!(result.evaluations.is_empty());
    }

    #[test]
    fn low_risk_policy_denies_medium_risk_fake_candidate() {
        let policy = policy(DaemonMode::ApplyLowRisk);
        let candidate = CandidateAction::fake(
            crate::actions::ActionId::new("fake-medium".to_owned()),
            SafetyClass::ReversibleMediumRisk,
        );

        assert!(candidate.safety_class() > policy.max_safety_class);
    }

    #[test]
    fn cgroup_provider_candidate_is_denied_when_cgroup_v2_capability_missing() {
        let policy = suggest_policy_with_compile_cgroup();
        let planner = CandidatePlanner::default_for_policy(&policy);
        let mut observation = observation();
        observation.primary_situation = SituationKind::CompileCpuBound;
        observation.focus_kind = Some(FocusGroupKind::Compile);
        observation.active_tasks = vec![ActiveTaskSnapshot {
            tid: (1234).into(),
            process_pid: (1234).into(),
            comm: "rustc".to_owned(),
            class: TaskClass::Compiler,
            process_starttime_ticks: Some(10),
            task_starttime_ticks: Some(10),
            cgroup_path: Some("/user.slice/app.scope".to_owned()),
        }];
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

        let cgroup = result
            .evaluations
            .iter()
            .find(|evaluation| evaluation.action_kind == "cgroup_placement")
            .expect("expected cgroup evaluation");
        assert!(
            cgroup
                .deny_reasons
                .contains(&CandidateDenyReason::CapabilityMissing)
        );
    }

    #[test]
    fn planner_denies_cgroup_candidate_outside_allowlist() {
        let policy = suggest_policy_with_compile_cgroup();
        let mut registry = CandidateProviderRegistry::default();
        registry.register(Box::new(StaticProvider {
            candidate: cgroup_candidate("/user.slice/not-allowlisted.slice"),
        }));
        let planner = CandidatePlanner::new(registry);
        let observation = observation();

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
                .contains(&CandidateDenyReason::CgroupTargetNotAllowlisted)
        );
    }

    /// The GPU negative control, offline: the same CPU-affinity action, judged by the same objective in the
    /// same mode, is inside the autonomous support registry for a game under scheduler pressure and outside
    /// it for a game that is GPU bound, where moving CPU threads cannot help. (The fixture observation lacks
    /// the objective's own signal, so both also carry `ObjectiveSignalMissing`; that is the fixture, not the
    /// workload.)
    #[test]
    fn a_cpu_affinity_action_is_outside_the_support_registry_for_a_gpu_bound_game_only() {
        use crate::autotune::objective::ObjectiveKind::GameRunnableLatency;
        let evaluate = |situation| {
            evaluate_static_candidate_with_confidence(
                DaemonMode::ApplyLowRisk,
                situation,
                FocusGroupKind::Game,
                cpu_affinity_candidate_for("gpu-negative", GameRunnableLatency),
                1.0,
            )
        };
        let pressure = evaluate(SituationKind::GameCpuSchedulerPressure);
        let gpu_bound = evaluate(SituationKind::GameGpuBound);
        assert!(
            !pressure
                .deny_reasons
                .contains(&CandidateDenyReason::NotInSupportRegistry),
            "{:?}",
            pressure.deny_reasons
        );
        assert!(
            gpu_bound
                .deny_reasons
                .contains(&CandidateDenyReason::NotInSupportRegistry),
            "{:?}",
            gpu_bound.deny_reasons
        );
        assert!(!gpu_bound.eligible);
    }

    fn deny_for_cpu_power(
        candidate: CandidateAction,
        operations: &[&str],
    ) -> (Vec<CandidateDenyReason>, Vec<String>, usize) {
        let mut policy = policy(DaemonMode::Suggest);
        policy
            .system_wide_allowlist
            .cpu_policies
            .insert("policy0".to_owned());
        for operation in operations {
            policy
                .system_wide_allowlist
                .operations
                .insert((*operation).to_owned());
        }
        let mut observation = observation_for_situation(
            SituationKind::GameCpuSchedulerPressure,
            FocusGroupKind::Game,
        );
        enable_capability_for_candidate(&mut observation, &candidate);
        let mut dry_runner = CountingDryRunner::default();
        let evaluation = evaluate_candidate_with_runner(
            &policy,
            &observation,
            &observation.capabilities,
            &ControllerRuntimeState::default(),
            candidate,
            1.0,
            &mut dry_runner,
        );
        (
            evaluation.deny_reasons,
            evaluation.deny_messages,
            dry_runner.calls,
        )
    }

    /// An action that names no target cannot be matched against the allowlist, so it is denied as unidentified, not
    /// waved through as matching nothing.
    #[test]
    fn a_system_wide_action_that_names_no_target_is_denied_as_unidentified() {
        let candidate = cpu_power_candidate("cpu-power-no-target");
        let (reasons, messages, calls) = deny_for_cpu_power(candidate, &["cpu_power"]);
        assert_eq!(calls, 0);
        assert!(reasons.contains(&CandidateDenyReason::SystemWideTargetNotAllowlisted));
        assert!(
            messages
                .iter()
                .any(|message| message.contains("not identified")),
            "{messages:?}"
        );
    }

    /// An allowlisted resource is still refused when its exact operation is not on the operation allowlist.
    #[test]
    fn an_allowlisted_resource_still_needs_its_operation_allowlisted() {
        let mut candidate = cpu_power_candidate("cpu-power-operation");
        let CandidateAction::CpuPower { plan } = &mut candidate else {
            panic!("expected CPU power candidate");
        };
        plan.policies = vec!["policy0".to_owned()];
        let (reasons, messages, calls) = deny_for_cpu_power(candidate.clone(), &[]);
        assert_eq!(calls, 0);
        assert!(reasons.contains(&CandidateDenyReason::SystemWideTargetNotAllowlisted));
        assert!(
            messages
                .iter()
                .any(|message| message.contains("operation allowlist")),
            "{messages:?}"
        );
        let operation = candidate.operation_kind().as_str().to_owned();
        let (reasons, messages, _) = deny_for_cpu_power(candidate, &[operation.as_str()]);
        assert!(
            !messages.iter().any(|message| message.contains("allowlist")),
            "{reasons:?} {messages:?}"
        );
    }
}
