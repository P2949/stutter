use super::{
    diagnostics::{
        diagnostic_raw_score_delta_f64, diagnostic_raw_score_delta_i64, normalize_owned_reason,
    },
    key::CandidateContextHashInput,
    model::{
        CandidateMemory, CandidateMemoryRecord, CandidateMemoryResult, CandidateResultRecordInput,
        WorkloadActionMemory,
    },
};
use crate::actions::ActionId;

/// How long actions are held back after the stored memory was lost.
const LOST_MEMORY_HOLD: std::time::Duration = std::time::Duration::from_secs(30 * 60);

impl CandidateMemory {
    pub fn record_attempt(
        &mut self,
        candidate: &crate::autotune::planning::candidate::CandidateAction,
        context: &CandidateContextHashInput,
        now_unix_nanos: u128,
        cooldown_expires_unix_nanos: Option<u128>,
    ) -> CandidateMemoryRecord {
        self.record_result(CandidateResultRecordInput {
            candidate,
            context,
            now_unix_nanos,
            result: CandidateMemoryResult::Tried,
            diagnostic_baseline_raw_score_total: None,
            diagnostic_current_raw_score_total: None,
            rollback_reason: None,
            cooldown_expires_unix_nanos,
        })
    }

    pub fn record_result(
        &mut self,
        input: CandidateResultRecordInput<'_>,
    ) -> CandidateMemoryRecord {
        let candidate = input.candidate;
        let context = input.context;
        let diagnostic_baseline_raw_score_total = input.diagnostic_baseline_raw_score_total;
        let diagnostic_current_raw_score_total = input.diagnostic_current_raw_score_total;
        let context_key = context.context_key();
        let identity_summary = context.identity_summary();
        let action_id = candidate.action_id();
        let record = CandidateMemoryRecord {
            action_id: action_id.clone(),
            environment: Some(Box::new(
                crate::daemon::state::DaemonProfileEnvironment::current(),
            )),
            candidate_name: candidate.candidate_name().to_owned(),
            last_tried_unix_nanos: input.now_unix_nanos,
            result: input.result,
            context_hash: context_key.clone(),
            identity_summary: Some(identity_summary),
            degraded_reason: None,
            score_delta: diagnostic_raw_score_delta_i64(
                diagnostic_baseline_raw_score_total,
                diagnostic_current_raw_score_total,
            ),
            rollback_reason: normalize_owned_reason(input.rollback_reason),
            cooldown_expires_unix_nanos: input.cooldown_expires_unix_nanos,
        };

        if let Some(existing) = self.records.iter_mut().find(|existing| {
            existing.action_id == action_id && existing.context_hash == context_key
        }) {
            *existing = record.clone();
        } else {
            self.records.push(record.clone());
        }

        self.record_workload_action(
            candidate,
            context,
            &record,
            diagnostic_baseline_raw_score_total,
            diagnostic_current_raw_score_total,
        );
        self.enforce_bounds();

        record
    }

    pub fn latest(&self) -> Option<&CandidateMemoryRecord> {
        self.records
            .iter()
            .max_by_key(|record| record.last_tried_unix_nanos)
    }

    /// Used only to hold a reapplication back, so a degraded record counts: not knowing which
    /// workload set a cooldown is no reason to drop it.
    pub fn last_for_action(&self, action_id: &ActionId) -> Option<&CandidateMemoryRecord> {
        self.records
            .iter()
            .filter(|record| &record.action_id == action_id)
            .max_by_key(|record| record.last_tried_unix_nanos)
    }

    fn record_workload_action(
        &mut self,
        candidate: &crate::autotune::planning::candidate::CandidateAction,
        context: &CandidateContextHashInput,
        record: &CandidateMemoryRecord,
        diagnostic_baseline_raw_score_total: Option<u64>,
        diagnostic_current_raw_score_total: Option<u64>,
    ) {
        let context = context.clone().normalized();
        let Some(workload_identity) = context.workload_identity.clone() else {
            return;
        };
        let action_id = candidate.action_id();
        let action_kind = candidate.action_kind().to_owned();
        let score_delta = diagnostic_raw_score_delta_f64(
            diagnostic_baseline_raw_score_total,
            diagnostic_current_raw_score_total,
        )
        .or(Some(0.0));
        let memory = WorkloadActionMemory {
            workload_hash: workload_identity.as_str().to_owned(),
            action_id: action_id.clone(),
            action_kind,
            objective: candidate.objective(),
            operation: Some(candidate.operation_kind()),
            situation: context.situation,
            last_result: record.result.clone(),
            score_delta,
            last_seen_unix_nanos: record.last_tried_unix_nanos,
            cooldown_until_unix_nanos: record.cooldown_expires_unix_nanos,
            exe_dev: context
                .target_executable
                .as_ref()
                .map(|fingerprint| fingerprint.dev()),
            exe_ino: context
                .target_executable
                .as_ref()
                .map(|fingerprint| fingerprint.ino()),
            cgroup_path: context.cgroup_path.clone(),
            identity_summary: context.workload_identity_summary(),
            topology_signature: context.cpu_topology_signature.clone(),
            degraded_reason: None,
        };

        if let Some(existing) = self.workload_actions.iter_mut().find(|existing| {
            existing.action_id == action_id
                && !existing.is_degraded()
                && existing.matches_context(&context)
        }) {
            *existing = memory;
        } else {
            self.workload_actions.push(memory);
        }
    }

    fn enforce_bounds(&mut self) {
        const MAX_RECORDS: usize = 512;
        const MAX_WORKLOAD_ACTIONS: usize = 512;

        if self.records.len() > MAX_RECORDS {
            self.records
                .sort_by_key(|record| std::cmp::Reverse(record.last_tried_unix_nanos));
            self.records.truncate(MAX_RECORDS);
        }
        if self.workload_actions.len() > MAX_WORKLOAD_ACTIONS {
            self.workload_actions
                .sort_by_key(|memory| std::cmp::Reverse(memory.last_seen_unix_nanos));
            self.workload_actions.truncate(MAX_WORKLOAD_ACTIONS);
        }
    }
}

/// Candidate memory sits beside the controller journal so a restart keeps what was already tried.
pub fn candidate_memory_path(journal_path: &std::path::Path) -> std::path::PathBuf {
    journal_path.with_file_name("candidate-memory.json")
}

impl CandidateMemory {
    /// A missing file starts empty. An unreadable or corrupt one never blocks startup, but what it
    /// held is unknown, so every action is held back for `LOST_MEMORY_HOLD` first.
    pub fn load(path: &std::path::Path) -> Self {
        Self::remove_stale_temporaries(path);
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                log::warn!("candidate memory unreadable at {}: {error}", path.display());
                return Self::lost();
            }
        };
        serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            log::warn!("candidate memory corrupt at {}: {error}", path.display());
            Self::lost()
        })
    }

    fn lost() -> Self {
        Self {
            held_until_unix_nanos: Some(
                crate::audit::unix_nanos_now().saturating_add(LOST_MEMORY_HOLD.as_nanos()),
            ),
            ..Self::default()
        }
    }

    pub fn save(&self, path: &std::path::Path) -> anyhow::Result<()> {
        let mut bytes = serde_json::to_vec(self)?;
        bytes.push(b'\n');
        Self::write_atomically(path, &bytes)
    }

    /// Writes the memory only when it differs from what this process last wrote (`last_saved`), so a
    /// controller that evaluates every second does not rewrite an unchanged file every second.
    /// Returns whether the file was written.
    pub fn save_if_changed(
        &self,
        path: &std::path::Path,
        last_saved: &mut Option<Vec<u8>>,
    ) -> anyhow::Result<bool> {
        let mut bytes = serde_json::to_vec(self)?;
        bytes.push(b'\n');
        if last_saved.as_deref() == Some(bytes.as_slice()) && path.exists() {
            return Ok(false);
        }
        Self::write_atomically(path, &bytes)?;
        *last_saved = Some(bytes);
        Ok(true)
    }

    /// One `write` of the whole buffer, a sync and a rename; a failure leaves no temporary file.
    fn write_atomically(path: &std::path::Path, bytes: &[u8]) -> anyhow::Result<()> {
        let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
        let written = Self::write_temporary(&temporary, bytes)
            .and_then(|()| std::fs::rename(&temporary, path).map_err(anyhow::Error::from));
        if written.is_err() {
            // A failed save must not leave its temporary file behind.
            let _ = std::fs::remove_file(&temporary);
        }
        written
    }

    fn write_temporary(temporary: &std::path::Path, bytes: &[u8]) -> anyhow::Result<()> {
        use std::io::Write;
        let mut file = std::fs::File::create(temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    }

    /// Removes temporaries left by processes that no longer exist (killed between creating the file and
    /// renaming it). A temporary whose process is alive may be mid-save and is kept.
    pub fn remove_stale_temporaries(path: &std::path::Path) {
        let (Some(directory), Some(name)) =
            (path.parent(), path.file_stem().and_then(|s| s.to_str()))
        else {
            return;
        };
        let prefix = format!("{name}.tmp-");
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(pid) = file_name
                .to_str()
                .and_then(|n| n.strip_prefix(&prefix))
                .and_then(|pid| pid.parse::<u32>().ok())
            else {
                continue;
            };
            if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}
