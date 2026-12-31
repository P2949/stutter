//! Unprivileged, bounded research request data. A digest is an identity, not authorization.
//!
//! Admission must additionally authenticate the caller and check the live session, policy,
//! installation, source identities, and exclusive resident lease before any launch or mutation.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

pub(crate) mod action_child;
pub(crate) mod action_coverage;
pub mod action_epochs;
pub(crate) mod action_gate;
pub mod action_latency;
pub(crate) mod analysis;
mod arm_cache_state;
pub(crate) mod arm_selection;
pub(crate) mod campaign_budget;
#[cfg_attr(not(test), expect(dead_code, reason = "staged"))]
pub(crate) mod child_intent;
mod child_judgement;
pub(crate) mod child_ledger;
#[cfg_attr(not(test), expect(dead_code, reason = "staged"))]
pub(crate) mod child_runner;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "drives the scheduler once child-study execution is wired"
    )
)]
pub(crate) mod child_study;
pub(crate) mod child_verify;
mod child_verify_exclusions;
mod child_verify_rules;
pub(crate) mod confined_read;
pub(crate) mod control_socket;
pub(crate) mod controller_provenance;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "emitted by the final report once the campaign runs"
    )
)]
pub(crate) mod crosswalk;
pub(crate) mod crosswalk_evidence;
pub(crate) mod crosswalk_producer;
#[expect(
    dead_code,
    reason = "P2's unprivileged verifier remains inactive until the owned Steam launcher is qualified"
)]
pub(crate) mod cyberpunk;
pub(crate) mod decision_facts;
pub(crate) mod deploy_qualification;
pub(crate) mod deploy_receipt;
#[cfg(feature = "wayland-probe")]
pub(crate) mod desktop_idle;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scores the live diagnosis once real pre-registered cases exist"
    )
)]
pub(crate) mod dispatch_context;
pub(crate) mod dispatch_select;
pub(crate) mod dispatcher;
pub(crate) mod driver;
#[cfg_attr(not(test), expect(dead_code, reason = "staged"))]
pub(crate) mod driver_attempts;
mod driver_failure;
pub(crate) mod effective_graphics;
pub(crate) mod entitlement;
pub(crate) mod evidence_archive;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "fed by the resident runtime's event path once a live game source is qualified"
    )
)]
pub mod evidence_producers;
pub(crate) mod fault_matrix;
pub(crate) mod feature_proof;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "arm environments are consumed by the real Steam host once it is qualified"
    )
)]
pub(crate) mod features;
pub use features::ResearchFactor;
pub(crate) mod atomic_recovery;
mod deferral_budget;
pub(crate) mod diagnosis_affinity;
pub(crate) mod diagnosis_confine;
mod digest_cache;
pub(crate) mod final_bundle;
pub(crate) mod frame_stats;
pub(crate) mod functional_probe;
pub(crate) mod funnel_driver;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "composed into the production host once the live launch is qualified"
    )
)]
pub(crate) mod game_facts;
pub(crate) mod gate_verdict;
pub(crate) mod gpu_attempt_marker;
mod gpu_bounded_read;
pub(crate) mod gpu_events;
pub(crate) mod gpu_health;
mod gpu_health_report;
pub(crate) mod gpu_journal_probe;
pub(crate) mod gpu_qualification;
pub(crate) mod gpu_qualification_discovery;
pub(crate) mod gpu_qualification_facts;
pub(crate) mod gpu_qualification_producer;
mod gpu_summary;
pub(super) mod host;
pub(crate) mod host_baseline;
pub(crate) mod host_hardware;
pub(crate) mod init_receipt;
mod init_schedule;
pub(crate) mod instrumentation_layers;
mod intent_identity;
mod journal;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "read by recovery once the launch transaction is wired into the driver"
    )
)]
pub(crate) mod launch_record;
pub(crate) mod launch_ticket;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "composed with the verified user manager once the live launch is qualified"
    )
)]
pub(crate) mod launch_txn;
mod lease;
pub(crate) mod lease_inspect;
pub(crate) mod loaded_runtime;
pub(crate) mod long_host;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "staged: no physical long-session driver exists to produce a record"
    )
)]
pub(crate) mod long_receipt;
pub(crate) mod long_session;
mod machine_check;
pub(crate) mod managed_capture;
pub(crate) mod metric_plan;
pub(crate) mod monitor_switch;
mod mounts;
pub(crate) mod native_context;
pub(crate) mod native_pacing;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "requires a qualified resident game observation source"
    )
)]
pub(crate) mod native_probe;
pub(crate) mod native_settings;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "supplied with the production fact provider once the live launch is qualified"
    )
)]
pub(crate) mod native_source;
pub mod newest_record;
pub(crate) mod oracle;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "staged: cases need a live controller diagnosis for an injected cause"
    )
)]
pub(crate) mod oracle_cases;
pub(crate) mod owned_cleanup;
pub(crate) mod owned_domain;
pub(crate) mod pilot_rule;
pub(crate) mod planner_observation;
mod platform_evidence;
mod platform_pressure;
pub(crate) mod procedure;
pub use gpu_health::state_blocked as gpu_state_blocked;
pub use platform_pressure::cpu_pressure_refusal_on_host;
mod capture_subset;
pub(crate) mod prefix_freeze;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "staged: the supervised initialization launch is a live action, not yet run"
    )
)]
pub(crate) mod prefix_init;
pub mod pressure_control;
pub(crate) mod profile_mappings;
pub(crate) mod protected_state;
pub(crate) mod raw_archive;
pub(crate) mod replication;
pub(crate) mod resident_membership;
pub mod resident_observation;
pub(crate) mod resident_observer;
pub(crate) mod route_driver;
pub(crate) mod scene_witness;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "staged: no device sink is supplied; the build keeps UnavailableInput"
    )
)]
pub(crate) mod scripted_input;
pub(crate) mod settings_binding;
pub(crate) mod telemetry_observer;
pub(crate) mod thermal;
pub mod thermal_admission;
pub(crate) mod treatment;
pub(crate) mod worker_provenance;
pub use treatment::{Treatment, TreatmentSpec};
mod later_games;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "P3 prefix proof is consumed only after the Steam dispatcher is qualified"
    )
)]
mod prefix;
#[cfg_attr(not(test), expect(dead_code, reason = "staged"))]
pub(crate) mod prefix_identity;
pub(crate) mod production_host;
#[cfg_attr(not(test), expect(dead_code, reason = "staged"))]
pub(crate) mod profile_applier;
#[cfg_attr(not(test), expect(dead_code, reason = "staged"))]
pub(crate) mod profile_hook;
mod protocol;
#[path = "research/proton/mod.rs"]
pub(crate) mod proton;
pub(crate) mod quality;
pub(crate) mod raw_verify;
pub(crate) mod reboot_resume;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "called by RecoveryJob once launch history recovery is enabled"
    )
)]
pub(crate) mod recovery_gather;
pub(crate) mod recovery_plan;
pub(crate) mod report;
pub(crate) mod report_store;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "P5 scheduling is consumed once the launcher is qualified"
    )
)]
pub(crate) mod scheduler;
mod session_env;
pub(crate) mod session_host;
pub(crate) mod settlement;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the production SteamPort is qualified against a live Steam first"
    )
)]
pub(crate) mod steam_host;
pub(crate) use later_games::later_games;
mod game_content;
mod steam_inventory;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "wired into the resident host after live Steam qualification"
    )
)]
pub(crate) mod steam_port;
pub(crate) mod study_entries;
#[cfg_attr(not(test), expect(dead_code, reason = "staged"))]
pub(crate) mod study_executor;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "written beside report.json once the final report is generated"
    )
)]
pub(crate) mod summary;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the driver calls it once the transient launch replaces the child spawn"
    )
)]
pub(crate) mod transient_launch;
mod unix_diag;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "user-session handoff is not enabled until its ownership and recovery gates are connected"
    )
)]
pub(crate) mod user_launcher;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "user-manager identity is not used until launch settlement and recovery are connected"
    )
)]
pub(crate) mod user_manager;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the physical launch stays gated by UnqualifiedSteamHost until qualification"
    )
)]
pub(crate) mod user_manager_port;
mod vdf;
pub(crate) mod verdict;
pub use journal::{AttemptOutcome, AttemptRecord, AttemptSlot, ResearchJournal};
pub use lease::{CampaignBlockReason, CampaignFacts, CampaignLease};
pub use protocol::{AuthenticatedRequest, ResearchRequest, receive_request};
pub(crate) use protocol::{MAX_RESPONSE_BYTES, read_frame as read_control_frame, reply_deadline};
pub(crate) use proton::{SteamClientIdentity, SteamProcessIdentity, inspect_proton_inventory};
pub use steam_inventory::{
    CyberpunkInstallation, SteamUpdateStatus, inspect_cyberpunk_installation,
};
pub(crate) use steam_inventory::{discover_cyberpunk_installation, discover_steam_libraries};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchGame {
    Cyberpunk2077,
}

mod study_root;
pub use study_root::StudyRootIdentity;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtonSource {
    ValveStable,
    ValveExperimental,
    CachyOs,
    CachyOsV3,
    Ge,
    Em,
}

impl ProtonSource {
    /// The private per-arm directory name (the serialized name): its own prefix, so nothing is inherited between arms.
    pub fn dir_name(self) -> &'static str {
        match self {
            Self::ValveStable => "valve_stable",
            Self::ValveExperimental => "valve_experimental",
            Self::CachyOs => "cachy_os",
            Self::CachyOsV3 => "cachy_os_v3",
            Self::Ge => "ge",
            Self::Em => "em",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchAction {
    CpuAffinityProfile,
    CgroupPlacement,
}

/// Campaign progress only. State does not itself authorize any process or mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchPhase {
    Requested,
    Preflight,
    Prepared,
    AwaitSafeWindow,
    Paused,
    Launching,
    Attesting,
    Warmup,
    Measuring,
    Sealing,
    Analysing,
    NextArm,
    Diagnosing,
    EligibleAction,
    Confirming,
    Restoring,
    Completed,
    Blocked,
    Aborted,
}

impl ResearchPhase {
    /// Check a transition; persistence and side effects are the resident controller's duty.
    pub fn permits(self, next: Self) -> bool {
        use ResearchPhase::*;
        matches!(
            (self, next),
            (Requested, Preflight)
                | (Preflight, Prepared)
                | (Prepared, AwaitSafeWindow)
                | (AwaitSafeWindow, Paused)
                | (Paused, AwaitSafeWindow)
                | (AwaitSafeWindow, Launching)
                | (Launching, Attesting)
                | (Attesting, Warmup)
                | (Warmup, Measuring)
                | (Launching | Attesting | Warmup | Measuring, Sealing)
                | (Sealing, Analysing)
                | (Analysing, NextArm)
                | (NextArm, AwaitSafeWindow)
                | (Analysing, Diagnosing)
                | (Diagnosing, EligibleAction)
                | (EligibleAction, Confirming)
                | (Confirming, Sealing)
                | (Restoring, Completed | Blocked | Aborted)
        ) || (!matches!(self, Completed | Blocked | Aborted | Restoring) && next == Restoring)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResearchTool {
    pub source: ProtonSource,
    /// Digest of the frozen tool identity; actual loaded code still needs attestation.
    pub identity_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResearchIntentV1 {
    pub schema_version: u32,
    pub game: ResearchGame,
    pub app_id: u32,
    pub uid: u32,
    pub boot_id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub study_root: Option<StudyRootIdentity>,
    /// The user's selected Steam Client Experimental branch and exact installed package identity.
    pub steam_client: SteamClientIdentity,
    /// Digest of the declared full Git revision and running binary SHA-256. Build provenance is independently qualified at deployment; this digest alone does not prove a clean tree.
    pub source_sha256: String,
    pub policy_sha256: String,
    pub game_executable_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher_executable_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_content_sha256: Option<String>,
    pub build_id: u64,
    pub tools: Vec<ResearchTool>,
    pub factors: Vec<ResearchFactor>,
    /// The value each authorized native setting factor selects on its on side; absent otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_values: Vec<native_settings::NativeValue>,
    pub actions: Vec<ResearchAction>,
    pub issued_unix_seconds: u64,
    pub deadline_unix_seconds: u64,
    pub max_active_seconds: u32,
    pub max_attempt_seconds: u32,
    pub max_owned_pressure_seconds_per_study: u32,
    pub max_attempts: u32,
    pub max_evidence_bytes: u64,
    pub desktop_research_consented: bool,
    /// Set only on the intent of one child study: the digest of that study in the frozen funnel.
    /// It makes the child's schedule, journal and report distinct from its siblings'. Absent on a
    /// whole-campaign intent, where it is not serialized, so existing digests are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_study_sha256: Option<String>,
    /// Only on a confirmation study's intent: the rule its pilot froze, digest-bound before any run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_rule: Option<pilot_rule::FrozenConfirmationRule>,
    /// Only on a feature or action study's intent: the factor or action it switches off and on over one fixed Proton build (see `treatment`). Absent otherwise, so existing digests are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub treatment: Option<TreatmentSpec>,
    /// The longest one attempt of a long-profile study may run (CP-LONG, PLAN section 7), authorized
    /// separately from `max_attempt_seconds`, which stays the short benchmark limit for every other
    /// attempt. Absent unless the operator authorized a long window, so existing digests are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_attempt_seconds: Option<u32>,
    /// Only on a child study's intent: whether its arms ran over cold or warm prefixes, observed before the study was created and sealed with it (a sidecar label could be edited after the fact).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_cohort: Option<String>,
    /// Only on a child study's intent: one arm's own shader or media caches were filled and another's empty when
    /// the study began, so it cannot qualify. Absent otherwise, so existing digests are unchanged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mixed_arm_caches: bool,
    /// The arms whose Wine prefix was cold when the campaign was issued: each gets one supervised,
    /// non-measuring initialization attempt (the funnel's `Init` study) before any screen. Frozen with the
    /// intent so the plan, and every digest bound to it, cannot be changed afterwards; absent for a
    /// campaign that needs none, so existing digests are unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefix_init_arms: Vec<ProtonSource>,
    /// Only on the intent of the `Init` child study: its attempts initialize a prefix and measure nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub initialization: bool,
    /// Plan the P6 diagnosis cases.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub diagnosis_cases: bool,
    /// Let D2 confine the game where it leaves competitors no physical core; absent, D2 is blocked there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub d2_confine_game: bool,
    /// May run on an unqualified deployment, and can never satisfy the final gate (PLAN P11).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub commissioning: bool,
    /// The compiler diagnosis case D3 may run; absent plans no D3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile_case: Option<oracle_cases::diagnosis_case::compile_load::CompileCase>,
    /// The one long work unit the operator authorized (CP-LONG, PLAN section 7), frozen with the intent so
    /// that what a long session must have played can be checked offline. Requires `long_attempt_seconds`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_work_unit: Option<long_session::LongWorkUnit>,
    /// The G6 obligation plan version a new admission froze: absent is the original plan (digests unchanged), `Some(2)` the split one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obligation_plan: Option<u32>,
    /// The managed frame capture every arm runs under (Audit 37 section 3); absent: uninstrumented, digests unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrumentation: Option<managed_capture::InstrumentationContractV1>,
    /// The campaign this one continues after a recorded reboot (P-05); absent: independent work, digests unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessor: Option<reboot_resume::PredecessorV1>,
}

impl ResearchIntentV1 {
    /// Validate the closed contract. This alone never grants execution authority.
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(self.schema_version == 1, "unsupported intent schema");
        anyhow::ensure!(
            self.predecessor.as_ref().is_none_or(|p| p.well_formed()),
            "malformed predecessor reference"
        );
        anyhow::ensure!(
            self.obligation_plan.is_none_or(|v| (2..=3).contains(&v)),
            "unknown fault obligation plan version"
        );
        // The arms to initialize are distinct authorized tools; an initialization child runs exactly them.
        anyhow::ensure!(
            self.prefix_init_arms
                .iter()
                .all(|arm| self.tools.iter().any(|tool| tool.source == *arm))
                && self.prefix_init_arms.iter().collect::<BTreeSet<_>>().len()
                    == self.prefix_init_arms.len()
                && (!self.initialization || self.child_study_sha256.is_some()),
            "invalid prefix initialization arms"
        );
        anyhow::ensure!(
            self.long_work_unit.as_ref().is_none_or(|unit| {
                unit.validate().is_ok()
                    && self
                        .long_attempt_seconds
                        .is_some_and(|window| unit.duration_seconds <= window)
            }),
            "the long work unit is invalid or does not fit the authorized long window"
        );
        anyhow::ensure!(
            self.app_id == 1_091_500 && self.build_id != 0,
            "invalid game identity"
        );
        self.steam_client.validate()?;
        self.instrumentation
            .iter()
            .try_for_each(|contract| contract.validate())?;
        anyhow::ensure!(
            self.study_root.is_none_or(|root| root.inode != 0),
            "invalid study root identity"
        );
        anyhow::ensure!(
            self.steam_client.branch == "publicbeta",
            "Cyberpunk research requires the installed Steam Client Experimental branch"
        );
        anyhow::ensure!(
            self.steam_client
                .process
                .as_ref()
                .is_some_and(|process| process.logged_in),
            "Steam Client Experimental has no nonzero account hint"
        );
        anyhow::ensure!(
            self.uid != 0 && self.desktop_research_consented,
            "missing user consent"
        );
        for value in [&self.boot_id, &self.session_id] {
            anyhow::ensure!(
                !value.is_empty()
                    && value.len() <= 128
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                "invalid session identity"
            );
        }
        if let Some(rule) = &self.confirmation_rule {
            anyhow::ensure!(
                self.child_study_sha256.is_some() && rule.is_consistent(),
                "invalid confirmation rule"
            );
        }
        if let Some(spec) = self.treatment {
            let authorized = spec.authorized_by(self);
            anyhow::ensure!(
                self.child_study_sha256.is_some()
                    && self
                        .confirmation_rule
                        .as_ref()
                        .is_none_or(|rule| rule.thermal_band.is_none() && rule.is_consistent())
                    && self.tools.len() == 1
                    && authorized,
                "invalid treatment"
            );
        }
        if let Some(child) = &self.child_study_sha256 {
            anyhow::ensure!(
                child.len() == 64
                    && child
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "invalid child study digest"
            );
        }
        intent_identity::validate(self)?;
        anyhow::ensure!(
            self.factors.iter().collect::<BTreeSet<_>>().len() == self.factors.len(),
            "duplicate factor"
        );
        native_settings::validate(&self.factors, &self.native_values)?;
        self.compile_case
            .iter()
            .try_for_each(|case| case.validate())?;
        anyhow::ensure!(
            self.actions.iter().collect::<BTreeSet<_>>().len() == self.actions.len(),
            "duplicate action"
        );
        let wall = self
            .deadline_unix_seconds
            .saturating_sub(self.issued_unix_seconds);
        anyhow::ensure!((1..=43_200).contains(&wall), "invalid wall deadline");
        anyhow::ensure!(
            self.max_active_seconds > 0
                && self.max_active_seconds <= 28_800
                && u64::from(self.max_active_seconds) <= wall,
            "invalid active budget"
        );
        anyhow::ensure!(
            long_session::attempt_limits_valid(self),
            "invalid attempt time limits"
        );
        anyhow::ensure!(
            self.max_owned_pressure_seconds_per_study <= 600
                && self.max_owned_pressure_seconds_per_study <= self.max_active_seconds
                && self.max_attempts > 0
                && self.max_attempts <= 1_000,
            "invalid attempt budget"
        );
        anyhow::ensure!(
            self.max_evidence_bytes > 0 && self.max_evidence_bytes <= 20 * 1024 * 1024 * 1024,
            "invalid evidence budget"
        );
        Ok(())
    }

    pub fn digest(&self) -> anyhow::Result<String> {
        self.validate()?;
        Ok(stutter_core::hash::sha256_hex(&serde_json::to_vec(self)?))
    }
}

#[cfg(test)]
#[path = "research_tests.rs"]
mod tests;
