//! PLAN.md 7.1: the identifiers an attempt's evidence carries, so that it is never joined by its file name. The
//! action's transaction identity (`action_tx_id`) is the `transaction` of its action receipt.
use serde::{Deserialize, Serialize};

use super::AttemptEvidenceV1;
use crate::autotune::research::{AttemptSlot, ResearchIntentV1};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptIdentity {
    pub study_digest: String,
    /// One try of one scheduled position.
    pub attempt_id: String,
    /// The group of positions in which every arm runs once.
    pub block_id: String,
    pub arm_id: String,
    /// One game process in one boot; `None` where the evidence names no process.
    pub game_session_id: Option<String>,
    /// What produced the frames or the route observations; `None` with no session.
    pub frame_source_id: Option<String>,
    pub boot_id: Option<String>,
    pub recorded_unix_nanos: u128,
    pub recorded_boottime_ns: u64,
}

impl AttemptEvidenceV1 {
    pub fn digest(&self) -> anyhow::Result<String> {
        Ok(stutter_core::hash::sha256_hex(&serde_json::to_vec(self)?))
    }

    pub(crate) fn validate_for(
        &self,
        slot: &AttemptSlot,
        intent: &ResearchIntentV1,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.schema_version == 1
                && self.slot_index == slot.index
                && self.average_fps.is_finite()
                && self.average_fps > 0.0,
            "invalid attempt evidence"
        );
        if let Some(native) = &self.native_completion {
            let tool = intent
                .tools
                .iter()
                .find(|tool| tool.source == slot.arm)
                .ok_or_else(|| anyhow::anyhow!("attempt tool is not authorized"))?;
            anyhow::ensure!(
                native.schema_version == 1
                    && native.app_id == intent.app_id
                    && native.build_id == intent.build_id
                    && native.process.uid == intent.uid
                    && native.process.app_id == intent.app_id
                    && native.process.build_id == intent.build_id
                    && native.process.start_ticks != 0
                    && native.process.pid.as_u32() > 1
                    && native.process.executable_sha256 == intent.game_executable_sha256
                    && native.proton_source == slot.arm
                    && native.proton_identity_sha256 == tool.identity_sha256
                    && native.metrics.average_fps.to_bits() == self.average_fps.to_bits()
                    && native.started_unix_nanos < native.completed_unix_nanos
                    && !native.files.is_empty()
                    && native.runtime_receipt_consistent(),
                "native completion does not match the frozen attempt"
            );
        }
        Ok(())
    }
}

/// When and in which boot evidence is recorded.
pub struct Recorded {
    pub boot_id: Option<String>,
    pub unix_nanos: u128,
    pub boottime_ns: u64,
}

impl Recorded {
    pub fn now() -> Self {
        Self {
            boot_id: stutter_core::boot::current_boot_id().ok(),
            unix_nanos: crate::audit::unix_nanos_now(),
            boottime_ns: crate::syscall::clock_gettime_ns(libc::CLOCK_BOOTTIME).unwrap_or_default(),
        }
    }
}

impl AttemptIdentity {
    pub fn of(
        slot: &AttemptSlot,
        arms_per_block: usize,
        evidence: &AttemptEvidenceV1,
        recorded: &Recorded,
    ) -> Self {
        let study = slot.study_sha256.get(..16).unwrap_or(&slot.study_sha256);
        let attempt_id = format!("{study}:{:04}:{}", slot.index, slot.attempt);
        let native = evidence.native_completion.as_deref();
        let long = evidence.long_session.as_deref();
        let process = native
            .map(|n| (n.process.pid.as_u32(), n.process.start_ticks))
            .or_else(|| long.map(|l| (l.process.pid.as_u32(), l.process.start_ticks)));
        let game_session_id = process.map(|(pid, start)| {
            let boot = recorded.boot_id.as_deref().unwrap_or("unknown-boot");
            format!("{boot}:{pid}:{start}")
        });
        let provider = if native.is_some() {
            "cyberpunk-native-benchmark"
        } else {
            "long-session-route"
        };
        Self {
            study_digest: slot.study_sha256.clone(),
            block_id: format!(
                "{study}:b{:04}",
                slot.index as usize / arms_per_block.max(1)
            ),
            arm_id: format!("{study}:{:?}", slot.arm),
            frame_source_id: game_session_id
                .as_ref()
                .map(|session| format!("{provider}@{session}")),
            game_session_id,
            attempt_id,
            boot_id: recorded.boot_id.clone(),
            recorded_unix_nanos: recorded.unix_nanos,
            recorded_boottime_ns: recorded.boottime_ns,
        }
    }

    /// Every identifier follows from the sealed slot and the evidence that carries it; the try is the one the journal
    /// sealed.
    pub fn check(
        &self,
        slot: &AttemptSlot,
        arms_per_block: usize,
        evidence: &AttemptEvidenceV1,
    ) -> anyhow::Result<()> {
        let expected = Self::of(
            slot,
            arms_per_block,
            evidence,
            &Recorded {
                boot_id: self.boot_id.clone(),
                unix_nanos: self.recorded_unix_nanos,
                boottime_ns: self.recorded_boottime_ns,
            },
        );
        anyhow::ensure!(
            *self == expected,
            "attempt identity does not match the sealed slot and evidence"
        );
        Ok(())
    }
}

/// How many scheduled positions make one block.
pub fn arms_per_block(intent: &ResearchIntentV1) -> usize {
    if intent.treatment.is_some() && intent.tools.len() == 1 {
        2
    } else {
        intent.tools.len()
    }
}

impl AttemptEvidenceV1 {
    /// Stamped before the evidence is judged and budgeted, so that what is stored is what was measured.
    pub(crate) fn stamp(&mut self, slot: &AttemptSlot, intent: &ResearchIntentV1) {
        let identity = AttemptIdentity::of(slot, arms_per_block(intent), self, &Recorded::now());
        self.identity = Some(Box::new(identity));
    }
}

/// The replay of every attempt's raw evidence, with each joined to its slot by what it carries.
pub(crate) fn verify_joined(
    evidence_dir: &std::fs::File,
    records: &[crate::autotune::research::AttemptRecord],
    intent: &ResearchIntentV1,
    results_for: &dyn Fn(crate::autotune::research::ProtonSource) -> std::path::PathBuf,
    long: Option<(&crate::autotune::research::long_session::LongWorkUnit, u32)>,
) -> anyhow::Result<crate::autotune::research::raw_verify::RawVerification> {
    let mut report = crate::autotune::research::raw_verify::verify_raw_evidence_for(
        evidence_dir,
        intent.uid,
        records,
        results_for,
        long,
    )?;
    require(
        &mut report,
        evidence_dir,
        intent.uid,
        records,
        arms_per_block(intent),
    )?;
    Ok(report)
}

/// Adds a problem for every completed attempt whose evidence cannot be joined to its slot by what it carries.
pub(crate) fn require(
    report: &mut crate::autotune::research::raw_verify::RawVerification,
    evidence_dir: &std::fs::File,
    uid: u32,
    records: &[crate::autotune::research::AttemptRecord],
    arms_per_block: usize,
) -> anyhow::Result<()> {
    let evidence = crate::autotune::research::report_store::read_evidence(evidence_dir, uid)?;
    for record in records {
        if !matches!(
            record.outcome,
            crate::autotune::research::AttemptOutcome::Completed { .. }
        ) {
            continue;
        }
        // A completed attempt without evidence is already a problem of the replay.
        let Some(item) = evidence.get(&record.slot.index) else {
            continue;
        };
        let joined = match &item.identity {
            Some(identity) => identity.check(&record.slot, arms_per_block, item),
            None => Err(anyhow::anyhow!("attempt evidence carries no identity")),
        };
        if let Err(error) = joined {
            report.verified = report.verified.saturating_sub(1);
            report
                .problems
                .push(crate::autotune::research::raw_verify::RawProblem {
                    slot_index: record.slot.index,
                    reason: format!("{error:#}"),
                });
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "attempt_identity_tests.rs"]
mod tests;
