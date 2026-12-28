//! Root-owned service policy and registry-derived operation envelope.
use std::os::unix::fs::MetadataExt;

use super::*;

/// Resolve the explicitly monitored desktop account from the local passwd database. No program is
/// run: a systemd unit has no dependable `PATH`, and an unknown account is refused (fail closed).
/// A service instance must never select root or interpret an account as command options.
pub(crate) fn controller_uid(user: &str) -> anyhow::Result<u32> {
    anyhow::ensure!(
        !user.is_empty()
            && user
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
        "invalid controller user"
    );
    let uid = uid_in_passwd(&fs::read_to_string("/etc/passwd")?, user)
        .with_context(|| format!("unknown controller user {user:?}"))?;
    anyhow::ensure!(
        uid != 0,
        "bounded controller must run as a non-root desktop user"
    );
    Ok(uid)
}

fn uid_in_passwd(passwd: &str, user: &str) -> Option<u32> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        if fields.next()? != user {
            return None;
        }
        fields.nth(1)?.parse().ok()
    })
}

pub fn run_privileged_service_worker(
    socket_path: &Path,
    user: &str,
    recover_only: bool,
) -> anyhow::Result<()> {
    let uid = controller_uid(user)?;
    let config_path = std::env::var_os("STUTTER_SERVICE_CONFIG")
        .map(PathBuf::from)
        .context("bounded worker requires a root-owned STUTTER_SERVICE_CONFIG")?;
    for path in config_path.ancestors() {
        let metadata = fs::metadata(path)?;
        anyhow::ensure!(
            metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
            "bounded worker configuration and ancestors must be root-owned and not group/world writable"
        );
    }
    let user_config = crate::config_file::load_user_config_at(&config_path)?;
    let mut config = crate::autotune::runtime::daemon_config_for_runtime_mode(
        crate::daemon_policy::DaemonMode::ApplyMediumRisk,
        crate::daemon_policy::ActionSource::AutotuneRuntime,
        None,
        None,
    );
    crate::config_file::apply_daemon_user_config_overrides(&mut config, Some(&user_config));
    // Only the root service environment selects a backend, never a socket request or user KPI.
    // Existing systemd units predate the tag. Unknown tags fail closed, not as qualified systemd.
    let backend = std::env::var_os("STUTTER_SERVICE_BACKEND");
    config.mode = service_backend_mode(
        backend
            .as_deref()
            .map(|value| {
                value
                    .to_str()
                    .ok_or(PrivilegedWorkerError::BoundedServiceBackendUnknown)
            })
            .transpose()?,
    )?;
    config.autotune.allow_medium_risk_apply =
        config.mode == crate::daemon_policy::DaemonMode::ApplyMediumRisk;
    config.safety.allow_high_risk = false;
    config.safety.allow_persistent_effects = false;
    let policy =
        crate::daemon_policy::build_daemon_policy(crate::daemon_policy::DaemonPolicyBuildInput {
            config: &config,
            remote_context: None,
        });
    let service = super::service_tokens::ServiceActionService::new(
        &std::env::var_os("HOME")
            .map(PathBuf::from)
            .context("service worker requires its private state HOME")?,
        uid,
        user_config
            .autotune
            .as_ref()
            .and_then(|config| config.validation_workload_cgroup.clone()),
    );
    // The controller can read the lifecycle of the transactions this worker issues from the worker's runtime directory
    // (the socket's own directory); the root-private home and audit stay private.
    let service = match socket_path.parent() {
        Some(runtime_dir) => service.with_research_export(runtime_dir, uid),
        None => service,
    };
    if recover_only {
        return service.recover_issued(&policy);
    }
    if let Err(error) = service.recover_issued(&policy) {
        log::error!("privileged_worker_startup_recovery_degraded error={error:#}");
    }
    super::worker::run_worker(socket_path, &service, Some((uid, policy)))
}

fn service_backend_mode(backend: Option<&str>) -> anyhow::Result<crate::daemon_policy::DaemonMode> {
    use crate::daemon_policy::DaemonMode;
    match backend {
        None | Some("systemd") => Ok(DaemonMode::ApplyMediumRisk),
        Some("openrc") => Ok(DaemonMode::Observe),
        Some(_) => Err(PrivilegedWorkerError::BoundedServiceBackendUnknown.into()),
    }
}

/// The service never accepts a caller-selected mutation ceiling. Its operation envelope is
/// derived from the product registry; live workload/health gates remain in the controller.
///
/// Controller claims are not witnesses of the worker's own. The worker checks identity (root and target start ticks),
/// the registered operation, objective and scope, the configured cgroup destination and the plan's age. It does not
/// observe the workload, so the plan's evidence lines, readiness and the health verdicts behind a request are the
/// controller's word alone.
pub(super) fn validate_request(request: &PrivilegedWorkerRequest) -> anyhow::Result<()> {
    let plan = match request {
        PrivilegedWorkerRequest::ApplyPrepared { plan, .. }
        | PrivilegedWorkerRequest::DryRun { plan, .. }
        | PrivilegedWorkerRequest::Rollback { plan, .. } => plan,
        PrivilegedWorkerRequest::Apply { .. } => {
            return Err(PrivilegedWorkerError::BoundedServiceRequiresPrepared.into());
        }
        PrivilegedWorkerRequest::Shutdown
        | PrivilegedWorkerRequest::SettleIssuedTokens
        | PrivilegedWorkerRequest::FenceStatus => {
            return Ok(());
        }
        PrivilegedWorkerRequest::CommitPrepared { .. } => {
            return Err(PrivilegedWorkerError::CommitRejected {
                reason: "commit without prepare".to_owned(),
            }
            .into());
        }
    };
    let candidate = plan.clone().into_plan_request()?.candidate;
    // A target named by PID alone could be a different task by the time it is changed. This holds
    // for every task-scoped operation, not only the ones registered today.
    if !matches!(request, PrivilegedWorkerRequest::Rollback { .. }) {
        anyhow::ensure!(
            super::revalidate::candidate_task_identities(&candidate)
                .iter()
                .all(|target| target.starttime_ticks.is_some_and(|ticks| ticks > 0)),
            PrivilegedWorkerError::CandidatePlanMetadataMismatch
        );
    }
    if !matches!(request, PrivilegedWorkerRequest::Rollback { .. })
        && let crate::autotune::planning::candidate::CandidateAction::CgroupPlacement { plan } =
            &candidate
    {
        anyhow::ensure!(
            plan.target_root_pid.is_some()
                && plan
                    .target_root_starttime_ticks
                    .is_some_and(|ticks| ticks > 0),
            PrivilegedWorkerError::CandidatePlanMetadataMismatch
        );
        anyhow::ensure!(
            plan.action
                .targets
                .iter()
                .all(|target| target.identity.process_pid.is_some()),
            PrivilegedWorkerError::CandidatePlanMetadataMismatch
        );
    }
    if !matches!(request, PrivilegedWorkerRequest::Rollback { .. })
        && let crate::autotune::planning::candidate::CandidateAction::CpuAffinityProfile { plan } =
            &candidate
    {
        anyhow::ensure!(
            profile_leaves_protected_tasks_alone(&plan.profile),
            "bounded_service_profile_reaches_protected_tasks"
        );
    }
    let descriptor = candidate.descriptor();
    anyhow::ensure!(
        candidate.operation_kind() == plan.operation
            && candidate.objective() == plan.objective
            && serde_json::to_value(&descriptor)? == serde_json::to_value(&plan.descriptor)?,
        "bounded_service_plan_mismatch"
    );
    anyhow::ensure!(
        descriptor.safety_class <= crate::actions::SafetyClass::ReversibleMediumRisk,
        "bounded_service_high_risk_denied"
    );
    let registered = crate::autotune::autonomous_support::AUTONOMOUS_CONTRACTS
        .iter()
        .any(|contract| {
            contract.operation == candidate.operation_kind()
                && contract.objective == candidate.objective()
                && contract.effect_scope == descriptor.effect_scope
        });
    anyhow::ensure!(
        registered
            && candidate
                .operation_kind()
                .prepared_transaction_implemented(),
        "bounded_service_operation_not_supported"
    );
    anyhow::ensure!(
        candidate.objective().descriptor().maturity
            == crate::autotune::objective::ObjectiveMaturity::Supported,
        "bounded_service_objective_not_supported"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unqualified_service_backend_cannot_inherit_apply_but_can_recover() {
        use crate::daemon_policy::{ActionSource, DaemonMode, DaemonPolicy, PolicyIntent};
        assert_eq!(
            service_backend_mode(None).unwrap(),
            DaemonMode::ApplyMediumRisk
        );
        assert_eq!(
            service_backend_mode(Some("systemd")).unwrap(),
            DaemonMode::ApplyMediumRisk
        );
        assert!(service_backend_mode(Some("OpenRC")).is_err());
        assert!(service_backend_mode(Some("")).is_err());
        let mut policy = DaemonPolicy::apply_medium_risk(ActionSource::AutotuneRuntime);
        policy.mode = service_backend_mode(Some("openrc")).unwrap();
        let plan = wire(crate::autotune::objective::ObjectiveKind::GameRunnableLatency);
        let candidate = plan.into_plan_request().unwrap().candidate;
        assert!(
            policy
                .check_action_with_context(
                    PolicyIntent::Apply,
                    &candidate.descriptor(),
                    &Default::default()
                )
                .is_err()
        );
        assert!(
            policy
                .check_action_with_context(
                    PolicyIntent::Rollback,
                    &candidate.descriptor(),
                    &Default::default()
                )
                .is_ok()
        );
    }
    fn wire(objective: crate::autotune::objective::ObjectiveKind) -> PrivilegedWorkerCandidatePlan {
        let candidate =
            crate::autotune::planning::candidate::CandidateAction::cpu_affinity_profile_for(
                crate::profiles::Profile {
                    name: "bounded-wire".into(),
                    rules: vec![crate::profiles::ProfileRule {
                        affinity: Some(crate::affinity::CpuMask::parse("0").unwrap()),
                        nice: None,
                        ionice: None,
                        match_class: vec![crate::process_tree::TaskClass::GameRenderThread],
                        match_comm: Vec::new(),
                    }],
                },
                std::process::id(),
                objective,
            );
        PrivilegedWorkerCandidatePlan::from_plan_request(&CandidatePlanRequest::from_candidate(
            candidate,
            crate::audit::unix_nanos_now(),
        ))
    }
    #[test]
    fn bounded_worker_derives_its_operation_envelope_from_registry_and_requires_prepare() {
        let plan = wire(crate::autotune::objective::ObjectiveKind::GameRunnableLatency);
        let request = PrivilegedWorkerRequest::ApplyPrepared {
            plan: plan.clone(),
            policy: crate::daemon_policy::DaemonPolicy::apply_medium_risk(
                crate::daemon_policy::ActionSource::Test,
            ),
            context: Default::default(),
            max_plan_age_nanos: 1_000_000_000,
        };
        let request: PrivilegedWorkerRequest =
            serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
        validate_request(&request).unwrap();
        let mut unsupported = request.clone();
        if let PrivilegedWorkerRequest::ApplyPrepared { plan, .. } = &mut unsupported {
            *plan = wire(crate::autotune::objective::ObjectiveKind::StutterScore);
        }
        assert!(validate_request(&unsupported).is_err());
        let unprepared = PrivilegedWorkerRequest::Apply {
            plan,
            policy: crate::daemon_policy::DaemonPolicy::apply_medium_risk(
                crate::daemon_policy::ActionSource::Test,
            ),
            context: Default::default(),
            max_plan_age_nanos: 1_000_000_000,
        };
        assert!(
            format!("{:#}", validate_request(&unprepared).unwrap_err())
                .contains("bounded_service_requires_prepared_transaction")
        );
        assert!(controller_uid("root").is_err());
        assert!(controller_uid("--help").is_err());
    }

    #[test]
    fn a_missing_or_zero_target_start_tick_is_refused_before_any_mutation() {
        use crate::{
            actions::cgroup::{CgroupPlacementAction, CgroupPlacementTarget},
            autotune::planning::{
                candidate::CandidateAction, executable_plan::CgroupPlacementActionPlan,
            },
        };
        let refusal = |candidate: CandidateAction| {
            let request = PrivilegedWorkerRequest::DryRun {
                plan: PrivilegedWorkerCandidatePlan::from_plan_request(
                    &CandidatePlanRequest::from_candidate(
                        candidate,
                        crate::audit::unix_nanos_now(),
                    ),
                ),
                policy: crate::daemon_policy::DaemonPolicy::apply_medium_risk(
                    crate::daemon_policy::ActionSource::Test,
                ),
                context: Default::default(),
                max_plan_age_nanos: 1_000_000_000,
            };
            validate_request(&request).err().is_some_and(|error| {
                format!("{error:#}").contains("candidate_plan_metadata_mismatch")
            })
        };
        let affinity = |ticks: Option<u64>| {
            let mut candidate = CandidateAction::cpu_affinity_profile_for(
                crate::profiles::Profile {
                    name: "bounded-wire".into(),
                    rules: vec![],
                },
                std::process::id(),
                crate::autotune::objective::ObjectiveKind::GameRunnableLatency,
            );
            if let CandidateAction::CpuAffinityProfile { plan } = &mut candidate {
                plan.tree_starttime_ticks = ticks;
            }
            candidate
        };
        let cgroup = |root: Option<u64>, task: Option<u64>| CandidateAction::CgroupPlacement {
            plan: CgroupPlacementActionPlan {
                name: "owned-game".into(),
                target_root_pid: Some(42),
                target_root_starttime_ticks: root,
                evidence: vec![],
                objective: crate::autotune::objective::ObjectiveKind::GameRunnableLatency,
                action: CgroupPlacementAction {
                    cgroup_root: "/sys/fs/cgroup".into(),
                    target_cgroup: "/owned/game".into(),
                    targets: vec![CgroupPlacementTarget {
                        identity: crate::actions::TaskIdentity {
                            tid: 42u32.into(),
                            process_pid: Some(42u32.into()),
                            comm: None,
                            starttime_ticks: task,
                        },
                        class: crate::process_tree::TaskClass::Game,
                    }],
                    cpuset_cpus: None,
                    cpuset_mems: None,
                },
            },
        };
        let nice = |ticks: Option<u64>| CandidateAction::Nice {
            plan: crate::autotune::planning::executable_plan::NiceActionPlan {
                name: "nice-42".into(),
                action: crate::actions::nice::NiceAction {
                    targets: vec![crate::actions::TaskIdentity {
                        tid: 42u32.into(),
                        process_pid: Some(42u32.into()),
                        comm: None,
                        starttime_ticks: ticks,
                    }],
                    nice: 5,
                    policy: crate::actions::nice::NicePolicy::default(),
                },
                target_root_pid: Some(42),
                evidence: vec![],
                objective: crate::autotune::objective::ObjectiveKind::DesktopInteractivity,
            },
        };
        for bad in [None, Some(0)] {
            assert!(refusal(nice(bad)), "{bad:?}");
        }
        assert!(!refusal(affinity(Some(100))));
        assert!(!refusal(cgroup(Some(100), Some(100))));
        for bad in [None, Some(0)] {
            assert!(refusal(affinity(bad)), "{bad:?}");
            assert!(refusal(cgroup(bad, Some(100))), "{bad:?}");
            assert!(refusal(cgroup(Some(100), bad)), "{bad:?}");
        }
    }

    #[test]
    fn the_controller_uid_comes_from_the_passwd_database_without_a_program() {
        let passwd = "root:x:0:0::/root:/bin/sh\nalice:x:1000:100::/home/alice:/bin/sh\nbad:x:nan:1::/:/bin/sh\n";
        assert_eq!(uid_in_passwd(passwd, "alice"), Some(1000));
        assert_eq!(uid_in_passwd(passwd, "alic"), None);
        assert_eq!(uid_in_passwd(passwd, "bad"), None);
    }
}

/// The planner's scope, checked again here: a rule applies only to the classes it names, so none may name a
/// compositor, audio or input class, and a rule naming none would reach every task. The one rule without a class
/// restores the whole online set.
fn profile_leaves_protected_tasks_alone(profile: &crate::profiles::Profile) -> bool {
    use crate::process_tree::TaskClass;
    !profile.rules.is_empty()
        && profile.rules.iter().all(|rule| {
            if rule.match_class.is_empty() {
                return rule.match_comm.is_empty()
                    && rule.affinity.as_ref().is_some_and(|mask| {
                        crate::affinity::CpuMask::online_cpus().is_ok_and(|online| *mask == online)
                    });
            }
            !rule.match_class.iter().any(|class| {
                matches!(
                    class,
                    TaskClass::AudioRealtime
                        | TaskClass::Input
                        | TaskClass::Compositor
                        | TaskClass::GameScope
                )
            })
        })
}

#[cfg(test)]
mod profile_scope_tests {
    use super::profile_leaves_protected_tasks_alone;
    use crate::{
        affinity::CpuMask,
        process_tree::TaskClass,
        profiles::{Profile, ProfileRule},
    };

    fn profile(affinity: CpuMask, match_class: Vec<TaskClass>) -> Profile {
        Profile {
            name: "test".to_owned(),
            rules: vec![ProfileRule {
                affinity: Some(affinity),
                nice: None,
                ionice: None,
                match_class,
                match_comm: Vec::new(),
            }],
        }
    }

    #[test]
    fn the_worker_refuses_a_profile_that_could_move_protected_tasks() {
        let one = CpuMask::parse("0").unwrap();
        let online = CpuMask::online_cpus().unwrap();
        assert!(profile_leaves_protected_tasks_alone(&profile(
            one.clone(),
            vec![TaskClass::GameRenderThread]
        )));
        assert!(profile_leaves_protected_tasks_alone(&profile(
            online.clone(),
            Vec::new()
        )));
        for class in [TaskClass::Compositor, TaskClass::AudioRealtime] {
            assert!(!profile_leaves_protected_tasks_alone(&profile(
                one.clone(),
                vec![TaskClass::Game, class]
            )));
        }
        if online != one {
            assert!(!profile_leaves_protected_tasks_alone(&profile(
                one,
                Vec::new()
            )));
        }
    }
}
