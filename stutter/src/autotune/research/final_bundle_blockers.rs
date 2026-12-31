//! For each reason a study or gate did not pass: the plan's own failure name where it has one (PLAN 7.1) and the
//! exact condition that would unblock it (PLAN 10). A reason not listed is stated as such, never given a guess.

/// `(this build's code, the plan's name, what must be true before trying again)`.
const CODES: [(&str, Option<&str>, &str); 123] = [
    (
        "BlockedDisplayChanged",
        None,
        "the frozen display connected in the frozen mode, refresh rate and VRR state, or a new intent",
    ),
    (
        "NotObservable",
        Some("HDRProtocolMissing"),
        "a qualified HDR output and a protocol for judging it",
    ),
    (
        "FramePrimaryClaimRejected",
        Some("UntrustedFrameSource"),
        "one healthy, lossless frame source bound to the game for every completed attempt",
    ),
    (
        "ResidentObservationRunnableFloor",
        Some("NoGameRunnableSamples"),
        "attempts with enough runnable events of the game and none lost",
    ),
    (
        "ActionNotIndicated",
        None,
        "a session in which the controller itself sees runnable pressure on the game",
    ),
    (
        "ActiveBudgetExceeded",
        Some("BudgetExhausted"),
        "a new intent authorizing more active time",
    ),
    (
        "AttemptTimeout",
        Some("NoBenchmarkCompletion"),
        "a run that finishes inside the authorized attempt time",
    ),
    (
        "BlockedActionChild",
        None,
        "a qualified long-session driver for action studies",
    ),
    (
        "BlockedCampaignOrStats",
        None,
        "a completed campaign whose comparisons meet their frozen rules",
    ),
    (
        "BlockedDesktopSession",
        Some("OccupiedSession"),
        "the authorized user's own desktop session, idle",
    ),
    (
        "BlockedDiskReserve",
        None,
        "the study filesystem's free-space reserve",
    ),
    (
        "BlockedGameInstallation",
        None,
        "the game installed and its manifest readable",
    ),
    (
        "BlockedGameUpdate",
        Some("GameUpdated"),
        "no pending game update; a campaign frozen on the installed build",
    ),
    (
        "BlockedGpuHealthProbeMissing",
        None,
        "a readable GPU health source",
    ),
    (
        "BlockedGpuStability",
        Some("GPUReset"),
        "the health stop resolved: a recorded GPU incident acknowledged by the operator, or the failure the sealed attempt names",
    ),
    (
        "BlockedGpuConfigurationDrifted",
        None,
        "the GPU configuration matching the one the attempt began under, which only a new attempt under a stable configuration provides",
    ),
    (
        "BlockedHardware",
        None,
        "hardware the plan names that this host does not have",
    ),
    (
        "BlockedHostIdentity",
        None,
        "the host, kernel and binary matching the frozen identity",
    ),
    (
        "BlockedHostRefreshPending",
        None,
        "a fresh host inventory collected after the previous campaign was retired",
    ),
    (
        "BlockedInvalidSceneContract",
        Some("NoComparableWorkUnit"),
        "a valid frozen scene contract for the long work unit",
    ),
    (
        "BlockedInvalidLongWorkUnit",
        Some("NoComparableWorkUnit"),
        "a valid authorized long work unit",
    ),
    (
        "BlockedLongWorkUnitExceedsAuthorizedWindow",
        Some("NoComparableWorkUnit"),
        "a unit no longer than the authorized long window",
    ),
    (
        "BlockedOccupiedSession",
        Some("OccupiedSession"),
        "a campaign whose desktop is idle before its deadline",
    ),
    (
        "BlockedMutationSlot",
        None,
        "no other validation override or mutable action active",
    ),
    (
        "BlockedNoComparableLongWorkUnit",
        Some("NoComparableWorkUnit"),
        "an authorized unit the long session can play",
    ),
    (
        "BlockedNoEligibleSource",
        None,
        "an installed, eligible Proton build for the study",
    ),
    (
        "BlockedNoFunctionalWitness",
        None,
        "a modelled witness showing the factor's backend in use",
    ),
    (
        "BlockedNoQualifiableBuild",
        None,
        "a build that takes the factor's switch and can prove what it did",
    ),
    (
        "BlockedNoSeparateCores",
        None,
        "a game whose allowed CPUs leave at least one physical core outside them",
    ),
    (
        "BlockedNoLongAttemptAuthorization",
        None,
        "an intent that authorizes long attempts",
    ),
    (
        "BlockedNoLongSessionDriver",
        Some("NoComparableWorkUnit"),
        "a session file naming a working input helper and route",
    ),
    (
        "BlockedPilotTooThin",
        None,
        "a pilot with enough valid pairs to freeze a rule",
    ),
    ("BlockedPolicy", None, "a plan that permits the dossier"),
    ("BlockedPolicyIdentity", None, "the policy the intent froze"),
    (
        "BlockedPredecessorCorrupt",
        None,
        "the predecessor study's records intact",
    ),
    (
        "BlockedPrefixNotInitialized",
        None,
        "the arm's prefix initialized by its initialization study",
    ),
    (
        "BlockedPrivilegedSteamLauncher",
        None,
        "an unprivileged launcher",
    ),
    (
        "BlockedProfileApplier",
        None,
        "a profile applier for the arm's settings file",
    ),
    (
        "BlockedProfileMapping",
        None,
        "the setting's list index observed once from the game's own file",
    ),
    (
        "BlockedProtonInventory",
        None,
        "a readable inventory of the installed Proton builds",
    ),
    (
        "BlockedProtonSources",
        None,
        "the six named Proton sources installed",
    ),
    (
        "BlockedNoDedicatedSlotBackend",
        None,
        "a qualified backend for the dedicated obligation slots",
    ),
    (
        "BlockedNoIsolatedLongSessionProvider",
        None,
        "an attested isolated long-session provider for the dedicated focus-interruption slot",
    ),
    (
        "BlockedScientificStudyStillOwned",
        None,
        "every scientific study settled before a dedicated slot launches",
    ),
    (
        "BlockedHealthHalt",
        None,
        "a legitimately cleared GPU health incident (never self-acknowledged)",
    ),
    (
        "BlockedNoNativeArm",
        None,
        "an authorized native arm in the campaign's intent",
    ),
    (
        "BlockedResearchConfiguration",
        None,
        "a valid research configuration for the resident controller",
    ),
    (
        "BlockedResearchStorage",
        None,
        "a private study directory on a filesystem with room",
    ),
    (
        "BlockedRebootTransitionUnverified",
        None,
        "the recorded handoff verified after its reboot with research reboot-verify",
    ),
    (
        "BlockedRetirementUnverified",
        None,
        "a retirement transaction that can be read and completed or abandoned",
    ),
    (
        "BlockedRouteDoesNotMatchTheUnit",
        Some("NoComparableWorkUnit"),
        "a session route equal to the authorized unit",
    ),
    (
        "BlockedRoutePhaseHasNoScript",
        Some("NoComparableWorkUnit"),
        "a script for every route phase",
    ),
    ("BlockedSaveUnreadable", None, "a readable save directory"),
    (
        "BlockedScreenUnavailable",
        None,
        "a screen with a viable arm",
    ),
    (
        "DesktopIdleExpired",
        Some("OccupiedSession"),
        "an idle desktop for the whole attempt",
    ),
    (
        "SafeWindowClosed",
        Some("OccupiedSession"),
        "an idle, clear session when the attempt launches",
    ),
    (
        "EvidenceBudgetExceeded",
        Some("BudgetExhausted"),
        "a new intent authorizing more evidence bytes",
    ),
    (
        "AuthorizationExpiredBeforeLaunch",
        Some("BudgetExhausted"),
        "a new intent with time left to launch in",
    ),
    (
        "ResourceExhausted",
        Some("BudgetExhausted"),
        "a new intent with the resources the study needs",
    ),
    (
        "LongSessionClockUnavailable",
        Some("ClockUncertain"),
        "a session clock the long work unit can be timed by",
    ),
    (
        "InstallationNotSettled",
        Some("GameUpdated"),
        "no pending game update",
    ),
    (
        "LaunchRefused",
        None,
        "a launch the host accepts; the service journal has the refusal",
    ),
    (
        "ScheduledToolUnavailable",
        None,
        "the scheduled Proton build installed and frozen in the intent",
    ),
    (
        "DispatchIdentityUnverified",
        None,
        "a dispatcher and dispatch directory matching their sealed identity",
    ),
    (
        "UndeclaredInstrumentation",
        None,
        "a game process carrying only the instrumentation the intent declares",
    ),
    (
        "NoLaunchedAttempt",
        None,
        "a long work unit whose attempt launched",
    ),
    (
        "InterruptedBeforeDispatch",
        None,
        "a new attempt after the interrupted one was retired",
    ),
    (
        "HistoricalSettled",
        None,
        "nothing: the record was settled without being run",
    ),
    (
        "EvidenceRejected",
        None,
        "evidence that validates for its scheduled attempt",
    ),
    (
        "AbortedIntegrity",
        None,
        "the integrity failure named by the sealed attempt resolved",
    ),
    (
        "DriverStorageFailed",
        None,
        "a study directory the service can create its records in",
    ),
    (
        "AdmissionPersistenceFailed",
        None,
        "campaign state the service can persist",
    ),
    (
        "CompositorCrash",
        None,
        "a compositor that stays up for the whole attempt",
    ),
    (
        "ProfileViolated",
        None,
        "every attempt run with the study's frozen graphics and pacing settings",
    ),
    (
        "UnprovenContext",
        None,
        "native results that report every setting the profile is judged on",
    ),
    (
        "IncompleteAttempts",
        None,
        "every scheduled attempt completed",
    ),
    (
        "ComparisonRefused",
        None,
        "enough comparable pairs under the frozen rule",
    ),
    (
        "ProfileSettingMismatch",
        None,
        "a settings file with the options and types the profile edits",
    ),
    (
        "ReadbackMismatch",
        None,
        "a settings file that keeps what was written to it",
    ),
    (
        "ProfileApplyFailed",
        None,
        "a study profile that can be applied to every arm",
    ),
    (
        "SettingsFileUnavailable",
        None,
        "a readable settings file in every arm's study prefix",
    ),
    (
        "NativeProbeAdmissionUnverified",
        None,
        "native probe admission verified for the attempt",
    ),
    (
        "StudyCacheIdentityUnverified",
        None,
        "the study's own caches verified before launch",
    ),
    (
        "InterruptedAfterDispatch",
        None,
        "a new attempt after the dispatched one was retired",
    ),
    (
        "EvidencePersistenceFailed",
        None,
        "evidence the study directory can persist",
    ),
    (
        "EvidenceBudgetUnreadable",
        None,
        "readable evidence accounting for the study",
    ),
    (
        "BlockedSourceIdentity",
        None,
        "the Stutter binary and source identity matching the frozen ones",
    ),
    (
        "GameBuildChanged",
        Some("GameUpdated"),
        "a campaign frozen on the installed game build",
    ),
    (
        "GameExecutableChanged",
        Some("GameUpdated"),
        "a campaign frozen on the installed game executable",
    ),
    (
        "ProtonIdentityChanged",
        Some("ProtonUpdated"),
        "the Proton builds matching the frozen identities",
    ),
    (
        "BlockedSteamAutomation",
        None,
        "Steam honouring the research dispatcher for the game",
    ),
    (
        "BlockedSteamClientIdentity",
        None,
        "the frozen Steam client installation and process",
    ),
    (
        "BlockedSteamLibraries",
        None,
        "readable Steam library folders",
    ),
    ("BlockedSteamLogin", None, "Steam running and logged in"),
    (
        "BlockedSteamLoginUnknown",
        None,
        "the running Steam client's own current session naming one signed-in account",
    ),
    (
        "BlockedSteamStarting",
        None,
        "the Steam client settling its sign-in after it started",
    ),
    (
        "BlockedSteamSessionEnvironment",
        None,
        "the Steam session's environment available to the launcher",
    ),
    (
        "BlockedDeploymentUnqualified",
        None,
        "a fresh deployment receipt, a whole passing smoke on the running system and the owner's review of it",
    ),
    (
        "BlockedCommissioningScope",
        None,
        "a commissioning intent without a long window or work unit, or a qualified deployment",
    ),
    (
        "BlockedConfinementUnsettled",
        None,
        "the game's D2 restriction proved off: end the game, or let the user manager answer",
    ),
    (
        "BlockedStudyStorage",
        None,
        "a private, writable study directory",
    ),
    (
        "BlockedTransientLauncherRequired",
        None,
        "the transient user-manager launcher",
    ),
    ("BlockedWrongUser", None, "the authorized user"),
    (
        "CampaignDeadline",
        Some("BudgetExhausted"),
        "a new intent with a later deadline",
    ),
    ("Cancelled", None, "a new campaign"),
    (
        "DeferredBudget",
        Some("BudgetExhausted"),
        "a follow-up campaign with budget for the frozen study",
    ),
    (
        "DesktopInterrupted",
        Some("OccupiedSession"),
        "a new campaign while the desktop stays idle",
    ),
    (
        "DiagnosisConditionUnproven",
        None,
        "an attempt in which the case's condition is shown to have held",
    ),
    (
        "EnvironmentInterrupted",
        None,
        "a new campaign in an undisturbed session",
    ),
    (
        "ExitedWithoutNativeResult",
        Some("NoBenchmarkCompletion"),
        "a build with which the benchmark completes",
    ),
    (
        "GpuReset",
        Some("GPUReset"),
        "the operator acknowledging the recorded GPU incident",
    ),
    (
        "IdentityMismatch",
        Some("WrongGame"),
        "the launched process being the frozen game",
    ),
    (
        "InvalidNativeResult",
        Some("NoBenchmarkCompletion"),
        "a native result the verifier accepts",
    ),
    (
        "PressureControlUnproven",
        None,
        "a control in which the load, the action and its restoration are all shown",
    ),
    (
        "RestoreUnproven",
        Some("RestoreFailed"),
        "the research settings restored and proven",
    ),
    (
        "RuntimeIdentityMismatch",
        Some("WrongFork"),
        "the game mapping the arm's own Proton build",
    ),
    (
        "SettlementUnproven",
        Some("RestoreFailed"),
        "the launched tree proven gone",
    ),
    (
        "SettlementUnverified",
        Some("RestoreFailed"),
        "the launched tree proven gone",
    ),
    (
        "SystemSuspendedDuringAttempt",
        Some("ClockUncertain"),
        "a new campaign during which the machine does not sleep",
    ),
    (
        "ThermalSensorUnavailable",
        None,
        "readable CPU and GPU temperature sensors",
    ),
    (
        "ThermalNearCriticalLimit",
        Some("ThermalDrift"),
        "a host that is well below its sensors' critical temperatures",
    ),
    (
        "ThermalDidNotSettle",
        Some("ThermalDrift"),
        "a host that holds steady inside the study's thermal band within its wait",
    ),
    (
        "ThermalBelowBand",
        Some("ThermalDrift"),
        "a study with an authorized warm-up that reaches its thermal band",
    ),
];

/// The plan's name and the unblock condition for a recorded reason.
/// The code as this table spells it, for a caller that must keep it beyond the message it came from.
pub fn listed(code: &str) -> Option<&'static str> {
    CODES
        .iter()
        .find(|entry| entry.0 == code)
        .map(|entry| entry.0)
}

pub fn lookup(code: &str) -> Option<(Option<&'static str>, &'static str)> {
    CODES
        .iter()
        .find(|entry| entry.0 == code)
        .map(|entry| (entry.1, entry.2))
}

/// The sentence the report appends to a study that did not qualify.
pub fn explain(code: &str) -> String {
    match lookup(code) {
        Some((Some(name), unblock)) => format!("plan code {name}; unblocks with {unblock}"),
        Some((None, unblock)) => format!("unblocks with {unblock}"),
        None => "no unblock condition is recorded for this reason".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_code_is_unique_and_uses_only_the_plans_own_names() {
        const PLAN: [&str; 19] = [
            "WrongGame",
            "WrongFork",
            "NoBenchmarkCompletion",
            "UntrustedFrameSource",
            "ClockUncertain",
            "NoGameRunnableSamples",
            "ExternalOwnerConflict",
            "GameUpdated",
            "ProtonUpdated",
            "OccupiedSession",
            "MissingInputHardware",
            "HDRProtocolMissing",
            "GPUReset",
            "ThermalDrift",
            "WorkerDenied",
            "RestoreFailed",
            "NoComparableWorkUnit",
            "UnsafeToResume",
            "BudgetExhausted",
        ];
        let codes: std::collections::BTreeSet<_> = CODES.iter().map(|entry| entry.0).collect();
        assert_eq!(codes.len(), CODES.len());
        assert!(
            CODES
                .iter()
                .filter_map(|entry| entry.1)
                .all(|name| PLAN.contains(&name))
        );
        assert!(explain("GpuReset").starts_with("plan code GPUReset; unblocks with"));
        assert!(explain("SomethingElse").starts_with("no unblock condition"));
    }

    /// Every `Blocked...` code the research sources emit has its condition here.
    #[test]
    fn every_blocked_code_in_the_sources_has_an_unblock_condition() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/autotune");
        let mut pending = vec![root];
        let mut missing = std::collections::BTreeSet::new();
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                    continue;
                }
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if !name.ends_with(".rs") || name.ends_with("_tests.rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for piece in text.split("\"Blocked").skip(1) {
                    let rest: String = piece
                        .chars()
                        .take_while(char::is_ascii_alphabetic)
                        .collect();
                    if !rest.is_empty() && piece[rest.len()..].starts_with('"') {
                        let code = format!("Blocked{rest}");
                        if lookup(&code).is_none() {
                            missing.insert(code);
                        }
                    }
                }
            }
        }
        assert!(missing.is_empty(), "{missing:?}");
    }
}
