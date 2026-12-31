//! Candidate evaluation and dry-run gating; this module owns turning proposals into planner evaluations.

use crate::{
    actions::ActionState,
    autotune::{
        active_config::{ActiveConfigMatch, ActiveConfigMatchInput},
        activity::ActivityLevel,
        autonomous_support::{AutonomousGateInput, autonomous_apply_gate},
        candidate_memory::CandidateContextHashInput,
        planning::{
            candidate::CandidateAction,
            denial::{CandidateDenyReason, normalize_evaluation_denials},
            dry_run::CandidateDryRunner,
            model::{CandidateEvaluation, CandidateEvaluationDraft},
            planner::PlannerInput,
            policy::{
                deny_reason_from_policy, mode_requires_autonomous_workload_family,
                policy_context_for_input, policy_family_denied, policy_family_enabled,
                policy_intent_for_mode,
            },
            ranking::rank_with_workload_memory,
        },
        providers::CandidateProposal,
    },
    daemon::{DaemonPolicy, policy::DaemonMode},
};

pub(crate) fn evaluate_proposals_with_runner<R: CandidateDryRunner>(
    input: PlannerInput<'_>,
    proposals: Vec<CandidateProposal>,
    dry_runner: &mut R,
) -> Vec<CandidateEvaluation> {
    proposals
        .into_iter()
        .map(|proposal| {
            let draft = evaluate_proposal_static(input, proposal);
            dry_run_candidate_if_still_eligible(input, draft, dry_runner)
        })
        .collect()
}

pub(crate) fn evaluate_proposal_static(
    input: PlannerInput<'_>,
    proposal: CandidateProposal,
) -> CandidateEvaluationDraft {
    let mut descriptor = proposal.candidate.descriptor();
    descriptor.confidence = Some(proposal.confidence);

    // Providers refuse only for want of a usable task snapshot.
    let mut deny_reasons = Vec::new();
    let mut deny_messages = proposal.deny_reasons.clone();
    if !deny_messages.is_empty() {
        deny_reasons.push(CandidateDenyReason::TargetSnapshotMissing);
    }

    if input.observation.activity_level == ActivityLevel::Idle
        && !matches!(
            input.observation.primary_situation,
            crate::autotune::situation::SituationKind::Idle
        )
    {
        deny_reasons.push(CandidateDenyReason::WorkloadIdle);
        deny_messages.push(format!(
            "workload activity is idle for non-idle situation {:?}",
            input.observation.primary_situation
        ));
    }

    if !policy_family_enabled(input.daemon_policy, &descriptor.action_kind) {
        deny_reasons.push(CandidateDenyReason::DisabledFamily);
        deny_messages.push(format!(
            "action family is not enabled by daemon policy: {}",
            descriptor.action_kind
        ));
    }

    if policy_family_denied(input.daemon_policy, &descriptor.action_kind) {
        deny_reasons.push(CandidateDenyReason::DeniedFamily);
        deny_messages.push(format!(
            "action family is denied by daemon policy: {}",
            descriptor.action_kind
        ));
    }

    if proposal.candidate.is_high_risk_system_adjacent() {
        deny_reasons.push(CandidateDenyReason::ManualOnlyHighRisk);
        deny_messages.push(proposal.candidate.manual_only_reason().unwrap_or_else(|| {
            "manual-only high-risk/system-adjacent candidate cannot be selected for live apply"
                .to_owned()
        }));
    }

    let policy_context = policy_context_for_input(input);
    if let Err(rejection) = input.daemon_policy.check_action_with_context(
        policy_intent_for_mode(input.daemon_policy.mode),
        &descriptor,
        &policy_context,
    ) {
        deny_reasons.push(deny_reason_from_policy(rejection.reason_code()));
        deny_messages.push(rejection.to_string());
    }

    if !input.observation.focus_confidence.is_finite()
        || input.observation.focus_confidence < input.daemon_policy.min_confidence
    {
        deny_reasons.push(CandidateDenyReason::FocusLowConfidence);
        deny_messages.push(format!(
            "focus confidence {:.3} below policy minimum {:.3}",
            input.observation.focus_confidence, input.daemon_policy.min_confidence
        ));
    }

    let situation_confidence = input.observation.situation.confidence;
    if !situation_confidence.is_finite()
        || situation_confidence < input.daemon_policy.min_confidence
    {
        deny_reasons.push(CandidateDenyReason::SituationLowConfidence);
        deny_messages.push(format!(
            "situation confidence {situation_confidence:.3} below policy minimum {:.3}",
            input.daemon_policy.min_confidence
        ));
    }

    let provider_confidence_threshold = input
        .daemon_policy
        .provider_confidence_threshold(&descriptor);
    if !proposal.confidence.is_finite() || proposal.confidence < provider_confidence_threshold {
        deny_reasons.push(CandidateDenyReason::ProviderConfidenceTooLow);
        deny_messages.push(format!(
            "provider confidence {:.3} below policy minimum {:.3} for mode {} action_kind={} safety={:?}",
            proposal.confidence,
            provider_confidence_threshold,
            input.daemon_policy.mode,
            descriptor.action_kind,
            descriptor.safety_class
        ));
    }

    if input.observation.focus_has_critical_realtime_warning() {
        deny_reasons.push(CandidateDenyReason::CriticalRealtimeWarning);
        deny_messages.push("critical realtime focus warning blocks mutation".to_owned());
    }

    let workload_policy = input
        .workload_policy
        .rule_for(input.observation.primary_situation);
    let validated_by_campaign = input
        .controller_state
        .validation_override
        .as_ref()
        .is_some_and(|grant| {
            grant.covers(
                proposal.candidate.operation_kind(),
                proposal.candidate.objective(),
                input.daemon_policy.source,
            )
        });
    if !validated_by_campaign && !workload_policy.allows_candidate(&proposal.candidate) {
        deny_reasons.push(CandidateDenyReason::WorkloadPolicyBlocked);
        deny_messages.push(format!(
            "workload policy for {:?} does not allow action family {}",
            input.observation.primary_situation,
            proposal.candidate.action_kind()
        ));
    }

    if mode_requires_autonomous_workload_family(input.daemon_policy.mode)
        && !validated_by_campaign
        && !workload_policy.allows_autonomous_candidate(&proposal.candidate)
    {
        deny_reasons.push(CandidateDenyReason::NotAutonomousForWorkload);
        deny_messages.push(format!(
            "workload policy for {:?} does not allow autonomous apply for action family {}; autonomous_families={:?}",
            input.observation.primary_situation,
            proposal.candidate.action_kind(),
            workload_policy.autonomous_families
        ));
    }

    if mode_requires_autonomous_workload_family(input.daemon_policy.mode) {
        let gate = AutonomousGateInput {
            operation: proposal.candidate.operation_kind(),
            objective: proposal.candidate.objective(),
            situation: input.observation.primary_situation,
            effect_scope: descriptor.effect_scope,
            source: input.daemon_policy.source,
            validation_override: input.controller_state.validation_override.as_ref(),
        };
        if let Err(denial) = autonomous_apply_gate(&gate) {
            deny_reasons.push(denial.deny_reason());
            deny_messages.push(denial.message(&gate));
        }

        // An experiment started on a baseline the objective cannot decide on would never
        // conclude; suggestions need no baseline and are unaffected.
        if let Some(reason) = crate::autotune::objective::baseline_unavailable_reason(
            proposal.candidate.objective(),
            &input.observation.objective_signals,
        ) {
            deny_reasons.push(CandidateDenyReason::ObjectiveSignalMissing);
            deny_messages.push(format!(
                "objective {:?} cannot decide on this baseline yet: {reason}",
                proposal.candidate.objective()
            ));
        }
    }

    if !workload_policy.allows_objective(proposal.candidate.objective()) {
        deny_reasons.push(CandidateDenyReason::ObjectiveNotAllowedForWorkload);
        deny_messages.push(format!(
            "workload policy for {:?} does not allow objective {:?}",
            input.observation.primary_situation,
            proposal.candidate.objective()
        ));
    }

    let memory_context =
        CandidateContextHashInput::from_observation(&proposal.candidate, input.observation, None);

    if !memory_context.has_workload_identity()
        && input
            .controller_state
            .candidate_memory
            .cooldown_remaining_for_action(
                &proposal.candidate.action_id(),
                input.observation.now_unix_nanos,
            )
            .is_some()
    {
        deny_reasons.push(CandidateDenyReason::CooldownActive);
        deny_messages.push("candidate action is cooling down".to_owned());
    }

    if input
        .controller_state
        .candidate_memory
        .cooldown_remaining_for_workload_action(
            &proposal.candidate,
            &memory_context,
            input.observation.now_unix_nanos,
        )
        .is_some()
    {
        deny_reasons.push(CandidateDenyReason::CooldownActive);
        deny_messages
            .push("candidate action is cooling down for this workload identity".to_owned());
    }

    if let Some(active_experiment) = input.controller_state.active_experiment.as_ref()
        && proposal
            .candidate
            .conflicts_with(&active_experiment.candidate)
    {
        deny_reasons.push(CandidateDenyReason::ConflictWithActiveAction);
        deny_messages.push(format!(
            "candidate conflict group {:?} conflicts with active experiment {} ({:?})",
            proposal.candidate.conflict_group(),
            active_experiment.candidate.candidate_name(),
            active_experiment.candidate.conflict_group()
        ));
    }

    if let Some(kept) = input
        .active_profile_state
        .and_then(|state| state.conflicting_kept_action(&proposal.candidate))
        && proposal.candidate.conflicts_with(&kept.candidate)
    {
        deny_reasons.push(CandidateDenyReason::ConflictWithKeptAction);
        deny_messages.push(format!(
            "candidate conflict group {:?} conflicts with kept action {} ({:?})",
            proposal.candidate.conflict_group(),
            kept.candidate.candidate_name(),
            kept.candidate.conflict_group()
        ));
    }

    if let Some(cgroup_target) = proposal.candidate.cgroup_target_path()
        && !input
            .daemon_policy
            .cgroup_targets
            .contains_path(cgroup_target)
    {
        deny_reasons.push(CandidateDenyReason::CgroupTargetNotAllowlisted);
        deny_messages.push(format!(
            "cgroup target {} is not allowlisted by daemon policy",
            cgroup_target.display()
        ));
    }

    if let Some(message) = system_wide_allowlist_denial(&proposal.candidate, input.daemon_policy) {
        deny_reasons.push(CandidateDenyReason::SystemWideTargetNotAllowlisted);
        deny_messages.push(message);
    }

    if let Some(snapshot) = input.observation.active_config_snapshot.as_ref() {
        use crate::{
            autotune::operation::MutationOperationKind as Op, integrations::user_intent as intent,
        };
        let targets: Vec<u32> = input
            .observation
            .active_tasks
            .iter()
            .map(|task| task.tid.as_u32())
            .collect();
        let conflict = match proposal.candidate.operation_kind() {
            Op::Nice => intent::explicit_nice_conflict(&snapshot.nice.per_tid, &targets)
                .map(|tid| (tid, "a non-default nice value")),
            Op::IoPrio => intent::explicit_ioprio_conflict(&snapshot.ionice.per_tid, &targets)
                .map(|tid| (tid, "an explicit I/O priority")),
            Op::Uclamp => intent::explicit_uclamp_conflict(&snapshot.uclamp.per_tid, &targets)
                .map(|tid| (tid, "a non-default utilization clamp")),
            Op::CpuAffinityProfile => widened_affinity(&proposal.candidate, input.observation)
                .map(|tid| (tid, "a CPU set narrower than the one proposed")),
            _ => None,
        };
        if let Some((tid, what)) = conflict {
            deny_reasons.push(CandidateDenyReason::UserExplicitSetting);
            deny_messages.push(format!(
                "task {tid} already has {what} set by the user or a launcher"
            ));
        }
    }

    if proposal.candidate.is_mutation_provider() && input.observation.external_owners.is_none() {
        deny_reasons.push(CandidateDenyReason::ExternallyOwnedResource);
        deny_messages.push(
            "external owner state is unknown or stale; refresh before applying mutation".to_owned(),
        );
    }

    if let Some(owners) = input.observation.external_owners.as_ref() {
        use crate::{
            autotune::operation::MutationOperationKind as Op,
            integrations::{
                SchedExt,
                sched_semantics::{Knob, knob_is_honored},
            },
        };
        let knob = match proposal.candidate.operation_kind() {
            Op::Nice => Some(Knob::Nice),
            Op::Uclamp => Some(Knob::Uclamp),
            _ => None,
        };
        let unverified = match (knob, &owners.sched_ext) {
            (Some(knob), SchedExt::Enabled { ops }) => (!knob_is_honored(Some(ops.as_str()), knob))
                .then(|| {
                    format!("the sched_ext scheduler {ops} is not verified to honor {knob:?}")
                }),
            (Some(knob), SchedExt::Unknown) => Some(format!(
                "the sched_ext state is unreadable, so {knob:?} is not verified to be honored"
            )),
            _ => None,
        };
        if let Some(message) = unverified {
            deny_reasons.push(CandidateDenyReason::SchedulerSemanticsUnverified);
            deny_messages.push(message);
        }
    }

    if let Some(reason) = crate::integrations::owner_denial(
        input.observation.external_owners.as_ref(),
        proposal.candidate.operation_kind(),
    ) {
        deny_reasons.push(CandidateDenyReason::ExternallyOwnedResource);
        deny_messages.push(format!("{reason}; stutter does not race another owner"));
    }

    if let Some(snapshot) = input.observation.active_config_snapshot.as_ref() {
        let active_config_input = ActiveConfigMatchInput {
            snapshot,
            active_tasks: &input.observation.active_tasks,
        };
        match proposal
            .candidate
            .matches_active_config(active_config_input)
        {
            ActiveConfigMatch::Matches { summary } => {
                deny_reasons.push(CandidateDenyReason::NoEffectiveChange);
                deny_messages.push(format!(
                    "candidate would not change active configuration: {summary}"
                ));
            }
            ActiveConfigMatch::Differs { .. } => {}
            ActiveConfigMatch::Unknown { summary } => {
                deny_reasons.push(CandidateDenyReason::ActiveConfigUnknown);
                deny_messages.push(format!(
                    "candidate active configuration is unknown: {summary}; restore or resync before applying this action"
                ));
            }
        }

        if let Some(active_experiment) = input.controller_state.active_experiment.as_ref()
            && proposal
                .candidate
                .conflicts_with(&active_experiment.candidate)
        {
            match active_experiment
                .candidate
                .matches_active_config(active_config_input)
            {
                ActiveConfigMatch::Differs { expected, actual } => {
                    deny_reasons.push(CandidateDenyReason::ExternalMutationDetected);
                    deny_messages.push(format!(
                        "active experiment no longer matches live state for conflict group {:?}; expected {}; actual {}; restore or resync before applying another conflicting action",
                        active_experiment.candidate.conflict_group(),
                        expected,
                        actual
                    ));
                }
                ActiveConfigMatch::Unknown { summary } => {
                    deny_reasons.push(CandidateDenyReason::ActiveConfigUnknown);
                    deny_messages.push(format!(
                        "active experiment configuration is unknown for conflict group {:?}: {summary}; restore or resync before applying another conflicting action",
                        active_experiment.candidate.conflict_group()
                    ));
                }
                ActiveConfigMatch::Matches { .. } => {}
            }
        }

        if let Some(state) = input.active_profile_state {
            for kept in state.kept_actions.values() {
                let conflicts_with_candidate = proposal.candidate.conflicts_with(&kept.candidate);
                match kept
                    .candidate
                    .matches_applied_config(&kept.rollback, active_config_input)
                {
                    ActiveConfigMatch::Differs { expected, actual } => {
                        deny_reasons.push(CandidateDenyReason::KeptActionNoLongerActive);
                        deny_messages.push(format!(
                            "kept action {} no longer matches live state; expected {}; actual {}; restore or resync before planning new candidates",
                            kept.candidate.candidate_name(),
                            expected,
                            actual
                        ));
                    }
                    ActiveConfigMatch::Unknown { summary } => {
                        deny_reasons.push(CandidateDenyReason::ActiveConfigUnknown);
                        if conflicts_with_candidate {
                            deny_messages.push(format!(
                                "kept action {} active configuration is unknown and conflicts with this candidate: {summary}; restore or resync before applying another conflicting action",
                                kept.candidate.candidate_name()
                            ));
                        } else {
                            deny_messages.push(format!(
                                "kept action {} active configuration is unknown: {summary}; restore or resync before planning new candidates",
                                kept.candidate.candidate_name()
                            ));
                        }
                    }
                    ActiveConfigMatch::Matches { .. } => {}
                }
            }
        }
    }

    normalize_evaluation_denials(&mut deny_reasons, &mut deny_messages);

    let candidate_name = proposal.candidate.candidate_name().to_owned();
    let action_kind = proposal.candidate.action_kind().to_owned();
    let mut evidence = proposal.candidate.evidence().to_vec();
    evidence.push(
        crate::autotune::planning::candidate::CandidateEvidence::new(
            "situation",
            format!("{:?}", input.observation.primary_situation),
            input.observation.situation.confidence,
        ),
    );

    CandidateEvaluationDraft {
        candidate_name,
        action_kind,
        descriptor,
        provider: proposal.provider.to_owned(),
        confidence: proposal.confidence,
        deny_reasons,
        deny_messages,
        evidence,
        objective: proposal.candidate.objective(),
        rank: Some(rank_with_workload_memory(
            proposal.rank_hint,
            input
                .controller_state
                .candidate_memory
                .workload_rank_hint(&proposal.candidate, &memory_context),
        )),
        candidate: proposal.candidate,
    }
}

fn widened_affinity(
    candidate: &CandidateAction,
    observation: &crate::autotune::observation::AutotuneObservation,
) -> Option<u32> {
    let CandidateAction::CpuAffinityProfile { plan } = candidate else {
        return None;
    };
    let snapshot = observation.active_config_snapshot.as_ref()?;
    let planned =
        crate::profiles::evaluate_profile_for_tasks(crate::profiles::ProfileEvaluationInput {
            profile: &plan.profile,
            active_tasks: &observation.active_tasks,
            topology: None,
        });
    crate::integrations::user_intent::affinity_widening_conflict(
        &snapshot.affinity.per_tid,
        planned
            .iter()
            .map(|task| (task.tid.as_u32(), task.requested_mask.as_str())),
    )
}

pub(crate) fn dry_run_candidate_if_still_eligible<R: CandidateDryRunner>(
    input: PlannerInput<'_>,
    draft: CandidateEvaluationDraft,
    dry_runner: &mut R,
) -> CandidateEvaluation {
    let mut deny_reasons = draft.deny_reasons;
    let mut deny_messages = draft.deny_messages;
    let mut dry_run_state = None;
    let high_risk_suggest_dry_run = input.daemon_policy.mode == DaemonMode::Suggest
        && input.daemon_policy.high_risk_dry_run
        && draft.candidate.is_high_risk_system_adjacent()
        && deny_reasons
            .iter()
            .all(|reason| *reason == CandidateDenyReason::ManualOnlyHighRisk);

    if deny_reasons.is_empty() || high_risk_suggest_dry_run {
        let record = dry_runner.dry_run(&draft.candidate);
        dry_run_state = Some(ActionState {
            applied: false,
            affected_tasks: record.affected_tasks,
            checked_tasks: record.affected_tasks,
            pending_changes: record.affected_tasks,
            warnings: record.warnings.clone(),
        });

        if !record.eligible {
            deny_reasons.push(if record.affected_tasks == 0 {
                CandidateDenyReason::DryRunMatchedZeroTasks
            } else {
                CandidateDenyReason::DryRunFailed
            });
            if let Some(reason) = &record.reason {
                deny_messages.push(reason.clone());
            }
        }

        if record.safety_class > input.daemon_policy.max_safety_class {
            deny_reasons.push(CandidateDenyReason::SafetyClassTooHigh);
            deny_messages.push(format!(
                "candidate safety {:?} exceeds mode maximum {:?}",
                record.safety_class, input.daemon_policy.max_safety_class
            ));
        }
    }

    normalize_evaluation_denials(&mut deny_reasons, &mut deny_messages);

    CandidateEvaluation {
        candidate_name: draft.candidate_name,
        action_kind: draft.action_kind,
        descriptor: draft.descriptor,
        provider: draft.provider,
        confidence: draft.confidence,
        eligible: deny_reasons.is_empty(),
        deny_reasons,
        deny_messages,
        evidence: draft.evidence,
        objective: draft.objective,
        rank: draft.rank,
        dry_run: dry_run_state,
        candidate: draft.candidate,
    }
}

fn system_wide_allowlist_denial(
    candidate: &CandidateAction,
    policy: &DaemonPolicy,
) -> Option<String> {
    let allowlist = &policy.system_wide_allowlist;

    let resource_denial = match candidate {
        CandidateAction::CpuPower { plan } => {
            if plan.policies.is_empty() {
                return Some(
                    "CPU power policy target is not identified or allowlisted by daemon policy"
                        .to_owned(),
                );
            }

            plan.policies
                .iter()
                .find(|target| !allowlist.cpu_policies.contains(*target))
                .map(|target| {
                    format!("CPU power policy {target} is not allowlisted by daemon policy")
                })
        }
        CandidateAction::GpuPower { plan } => {
            let pci_id = plan.pci_id.as_deref();

            (!allowlist.allows_gpu(&plan.action.drm_card, pci_id)).then(|| match pci_id {
                Some(pci_id) => format!(
                    "GPU target {} ({pci_id}) is not allowlisted by daemon policy",
                    plan.action.drm_card
                ),
                None => format!(
                    "GPU target {} is not allowlisted by daemon policy",
                    plan.action.drm_card
                ),
            })
        }
        CandidateAction::IrqAffinity { plan } => {
            (!allowlist.allows_irq_device(&plan.action.device_hint)).then(|| {
                format!(
                    "IRQ device {} is not allowlisted by daemon policy",
                    plan.action.device_hint
                )
            })
        }
        CandidateAction::VmKnob { plan } => plan
            .action
            .changes
            .iter()
            .find(|change| !allowlist.allows_vm_knob(&change.path))
            .map(|change| {
                format!(
                    "VM knob {} is not allowlisted by daemon policy",
                    change.path.display()
                )
            }),
        _ => None,
    };
    // A resource that is allowlisted still needs its exact operation allowlisted.
    resource_denial.or_else(|| {
        (candidate.effect_scope().is_system_wide_resource()
            && !allowlist.allows_operation(candidate.operation_kind().as_str()))
        .then(|| {
            format!(
                "operation {} is not on the system-wide operation allowlist",
                candidate.operation_kind().as_str()
            )
        })
    })
}
