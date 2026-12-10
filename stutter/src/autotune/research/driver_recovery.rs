//! Restart reconciliation for started, unsealed attempts.

use std::{fs::File, os::fd::AsFd};

use super::{AttemptOutcome, AttemptRecord, AttemptSlot, Driver};

impl Driver {
    /// Settle an attempt that was durably started but never sealed before a restart. The frozen
    /// dispatch context is reconstructed from its durable record and re-verified against the
    /// intent, the independent observations are gathered, and only a provably settled attempt is
    /// sealed as failed (never replayed). Anything unproven stays `UnsafeToResume`.
    pub fn recover_interrupted(
        &mut self,
        adopted: AttemptSlot,
        same_boot: bool,
        mut witnesses: super::super::recovery_gather::RecoveryWitnesses,
        now: u64,
    ) -> anyhow::Result<super::super::recovery_plan::RecoveryDecision> {
        use super::super::recovery_plan::{AttemptState, RecoveryDecision, decide, facts_from};
        let digest = self.intent.digest()?;
        let attempt_dir =
            match crate::syscall::openat_dir_nofollow(self.root.as_fd(), &adopted.dir_name()) {
                Ok(dir) => File::from(dir),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    anyhow::ensure!(
                        (witnesses.outstanding_worker_tokens)()? == 0
                            && (witnesses.transactions_restored)()?,
                        "UnsafeToResume: pre-dispatch worker restoration is unproven"
                    );
                    self.journal.seal(AttemptRecord {
                        slot: adopted,
                        outcome: AttemptOutcome::Failed {
                            code: "InterruptedBeforeDispatch".into(),
                        },
                    })?;
                    return Ok(RecoveryDecision::RetireAndSealFailed(
                        "InterruptedBeforeDispatch",
                    ));
                }
                Err(error) => return Err(error.into()),
            };
        let context = super::super::dispatch_context::read_context(&attempt_dir, self.intent.uid)?;
        anyhow::ensure!(
            context.slot == adopted && context.intent.digest()? == digest,
            "UnsafeToResume: the recovered dispatch context differs from the frozen attempt"
        );
        let unit =
            super::super::user_launcher::launch_unit_name(&digest, adopted.index, adopted.attempt)?;
        let super::super::recovery_gather::RecoveryWitnesses {
            mut unit_state,
            mut unit_invocation,
            mut process_tree_settled,
            mut outstanding_worker_tokens,
            mut transactions_restored,
            claim_verifier,
            worker_history: _,
        } = witnesses;
        let observations = super::super::recovery_gather::gather(
            &attempt_dir,
            self.intent.uid,
            AttemptState::StartedUnsealed,
            same_boot,
            &unit,
            super::super::recovery_gather::Witnesses {
                unit_state: &mut *unit_state,
                unit_invocation: &mut *unit_invocation,
                process_tree_settled: &mut || process_tree_settled(&attempt_dir, &context),
                outstanding_worker_tokens: &mut *outstanding_worker_tokens,
                transactions_restored: &mut *transactions_restored,
            },
        )?;
        let decision = decide(&facts_from(&observations));
        match decision {
            RecoveryDecision::RetireAndSealFailed(code) => {
                self.claim_verifier = Some(claim_verifier);
                self.issued_tickets = Some(context.tickets.values().cloned().collect());
                self.armed_context = Some(context);
                self.seal(adopted, AttemptOutcome::Failed { code: code.into() }, now)?;
                Ok(decision)
            }
            RecoveryDecision::ResumeAtBoundary => {
                anyhow::bail!("UnsafeToResume: an unsealed attempt has no resumable boundary")
            }
            RecoveryDecision::UnsafeToResume(reason) => {
                anyhow::bail!("UnsafeToResume: {reason}")
            }
        }
    }
}
