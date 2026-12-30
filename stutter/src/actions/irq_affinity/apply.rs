use std::path::{Path, PathBuf};

use anyhow::Context;

use super::{
    model::{IrqAffinityAction, IrqAffinityPolicy, IrqAffinityRisk, IrqAffinitySnapshot},
    sysfs::{
        NotOpened, ensure_writable_file, normalize_affinity, read_irq_device_hint, read_trimmed,
        write_trimmed,
    },
    validate::{validate_affinity_value, validate_irq_identity, validate_policy_and_request},
};
use crate::actions::{
    ActionBoundaryError, ActionId, ActionState, ActionWarning, IrqAffinityRestoreRecord,
    RollbackToken, SafetyClass, TuningAction,
    rollback::{
        RollbackCandidate, RollbackHandler, RollbackPreview, RollbackResult, token_dry_run_preview,
        token_restore_result,
    },
};

pub(crate) struct IrqAffinityRollbackHandler;

impl RollbackHandler for IrqAffinityRollbackHandler {
    fn id(&self) -> &'static str {
        "irq-affinity-rollback"
    }

    fn discover(&self) -> anyhow::Result<Vec<RollbackCandidate>> {
        Ok(Vec::new())
    }

    fn dry_run(&self, _: &RollbackCandidate) -> anyhow::Result<RollbackPreview> {
        Err(
            ActionBoundaryError::missing_explicit_rollback_token(self.id(), "irq-affinity-restore")
                .into(),
        )
    }

    fn restore(&self, _: RollbackCandidate) -> anyhow::Result<RollbackResult> {
        Err(
            ActionBoundaryError::missing_explicit_rollback_token(self.id(), "irq-affinity-restore")
                .into(),
        )
    }

    fn supports_token(&self, token: &RollbackToken) -> bool {
        token.as_irq_affinity_restore().is_some()
    }

    fn dry_run_token(&self, token: &RollbackToken) -> anyhow::Result<RollbackPreview> {
        if !self.supports_token(token) {
            return Err(ActionBoundaryError::unsupported_rollback_token(
                self.id(),
                "irq-affinity-restore",
                token.kind(),
            )
            .into());
        }
        Ok(token_dry_run_preview(
            self.id(),
            token,
            "irq-affinity-restore",
        ))
    }

    fn restore_token(&self, token: &RollbackToken) -> anyhow::Result<RollbackResult> {
        let Some(records) = token.as_irq_affinity_restore() else {
            return Err(ActionBoundaryError::unsupported_rollback_token(
                self.id(),
                "irq-affinity-restore",
                token.kind(),
            )
            .into());
        };

        let mut restored = 0usize;
        let mut skipped = 0usize;
        let mut messages = Vec::new();

        for record in records {
            let irq_dir = Path::new("/proc/irq").join(record.irq.to_string());
            if !irq_dir.is_dir() {
                skipped += 1;
                messages.push(format!("IRQ {} directory disappeared", record.irq));
                continue;
            }

            match read_irq_device_hint(&irq_dir) {
                Ok(device_hint) if device_hint == record.device_hint => {}
                Ok(device_hint) => {
                    skipped += 1;
                    messages.push(format!(
                        "IRQ {} device mapping changed: expected {:?}, actual {:?}",
                        record.irq, record.device_hint, device_hint
                    ));
                    continue;
                }
                Err(err) => {
                    skipped += 1;
                    messages.push(format!(
                        "IRQ {} device mapping unreadable during rollback: {err:#}",
                        record.irq
                    ));
                    continue;
                }
            }

            let path = irq_dir.join("smp_affinity");
            write_trimmed(&path, &record.original_smp_affinity).with_context(|| {
                format!(
                    "failed to restore IRQ {} smp_affinity via {}",
                    record.irq,
                    path.display()
                )
            })?;
            // A write that was accepted is not yet a mask that is back.
            let back = read_trimmed(&path).is_ok_and(|now| {
                normalize_affinity(&now) == normalize_affinity(&record.original_smp_affinity)
            });
            anyhow::ensure!(
                back,
                "IRQ {} smp_affinity was written and does not read back as the original",
                record.irq
            );
            restored += 1;
        }

        Ok(token_restore_result(
            self.id(),
            token,
            restored,
            skipped,
            messages,
        ))
    }
}

/// Where the kernel says what it manages, when IRQ debugfs is built and readable.
const IRQ_DEBUG_ROOT: &str = "/sys/kernel/debug/irq/irqs";

/// Why a write did not happen. A refusal alone does not say the interrupt is managed: only the kernel's own flag does.
fn write_refusal(error: &anyhow::Error, irq_debug: &Path) -> Option<(&'static str, &'static str)> {
    if error.downcast_ref::<NotOpened>().is_some() {
        // Only a refusal of permission is a denial; a file that is gone or a process out of descriptors is not.
        let denied = error.chain().any(|cause| {
            cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.raw_os_error(),
                    Some(libc::EACCES | libc::EPERM | libc::EROFS)
                )
            })
        });
        if !denied {
            return None;
        }
        return Some((
            "IrqAffinityDenied",
            "the file did not open for writing, so nothing is known about the interrupt",
        ));
    }
    let refused = error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::raw_os_error)
            .is_some_and(|code| code == libc::EPERM || code == libc::EIO)
    });
    if !refused {
        return None;
    }
    let managed =
        std::fs::read_to_string(irq_debug).is_ok_and(|text| text.contains("IRQD_AFFINITY_MANAGED"));
    Some(if managed {
        (
            "IrqAffinityKernelManaged",
            "the kernel manages this interrupt's placement",
        )
    } else {
        (
            "IrqAffinityPlacementRefused",
            "the kernel refused the placement; whether it manages the interrupt is not known",
        )
    })
}

impl IrqAffinityAction {
    pub fn preflight_with_policy(
        &self,
        policy: &IrqAffinityPolicy,
    ) -> anyhow::Result<Vec<ActionWarning>> {
        self.preflight_at(policy)
    }

    pub fn dry_run_with_policy(&self, policy: &IrqAffinityPolicy) -> anyhow::Result<ActionState> {
        self.dry_run_at(policy)
    }

    pub fn verify_with_policy(&self, policy: &IrqAffinityPolicy) -> anyhow::Result<ActionState> {
        self.verify_at(policy)
    }

    pub fn apply_with_policy(&self, policy: &IrqAffinityPolicy) -> anyhow::Result<RollbackToken> {
        self.apply_through(policy, write_trimmed, Path::new(IRQ_DEBUG_ROOT))
    }

    /// The mask was written and cannot be shown to be what was asked for: put the old one back before saying so,
    /// because no token leaves here to do it later.
    fn undo_unverified(
        &self,
        write: fn(&Path, &str) -> anyhow::Result<()>,
        original: &str,
        found: &str,
    ) -> anyhow::Error {
        let path = self.smp_affinity_path();
        let restored = write(&path, original).is_ok()
            && read_trimmed(&path)
                .is_ok_and(|now| normalize_affinity(&now) == normalize_affinity(original));
        let outcome = if restored {
            "the original mask is restored"
        } else {
            "the original mask could NOT be shown to be restored"
        };
        ActionBoundaryError::restore_failed(
            "irq_affinity",
            format!(
                "IrqAffinityVerificationFailed: IRQ {} smp_affinity requested={} {found}; {outcome} (original={original})",
                self.irq, self.smp_affinity
            ),
        )
        .into()
    }

    pub(super) fn apply_through(
        &self,
        policy: &IrqAffinityPolicy,
        write: fn(&Path, &str) -> anyhow::Result<()>,
        irq_debug_root: &Path,
    ) -> anyhow::Result<RollbackToken> {
        let snapshot = self.collect_snapshot(policy).map_err(|error| {
            // A file that does not open is found here, before any write is tried.
            match write_refusal(&error, Path::new("")) {
                Some((code, meaning)) if error.downcast_ref::<NotOpened>().is_some() => {
                    error.context(format!("{code}: IRQ {}: {meaning}", self.irq))
                }
                _ => error,
            }
        })?;
        let path = self.smp_affinity_path();

        if snapshot.smp_affinity.trim() != self.smp_affinity.trim() {
            if let Err(error) = write(&path, &self.smp_affinity) {
                let debug = irq_debug_root.join(self.irq.to_string());
                if let Some((code, meaning)) = write_refusal(&error, &debug) {
                    // "Nothing was changed" is said of a mask read back as it was, not inferred from the refusal.
                    let found = match read_trimmed(&path) {
                        Ok(now)
                            if normalize_affinity(&now)
                                == normalize_affinity(&snapshot.smp_affinity) =>
                        {
                            None
                        }
                        Ok(_) => Some("and the mask differs"),
                        Err(_) => Some("and the mask could not be read back"),
                    };
                    if let Some(found) = found {
                        let found = format!("the write was refused ({error:#}) {found}");
                        return Err(self.undo_unverified(write, &snapshot.smp_affinity, &found));
                    }
                    return Err(ActionBoundaryError::InvalidRequest {
                        action_kind: "irq_affinity",
                        reason: format!(
                            "{code}: IRQ {} ({}): {meaning}; nothing was changed ({error:#})",
                            self.irq, self.device_hint
                        ),
                    }
                    .into());
                }
                return Err(error.context(format!("failed to write IRQ {} smp_affinity", self.irq)));
            }

            let found = match read_trimmed(&path) {
                Ok(after)
                    if normalize_affinity(&after) == normalize_affinity(&self.smp_affinity) =>
                {
                    None
                }
                Ok(after) => Some(format!("actual={after}")),
                Err(error) => Some(format!("unreadable ({error:#})")),
            };
            if let Some(found) = found {
                return Err(self.undo_unverified(write, &snapshot.smp_affinity, &found));
            }
        }

        Ok(RollbackToken::IrqAffinityRestore {
            records: vec![IrqAffinityRestoreRecord {
                irq: snapshot.irq,
                device_hint: snapshot.device_hint,
                original_smp_affinity: snapshot.smp_affinity,
            }],
        })
    }

    pub(super) fn preflight_at(
        &self,
        policy: &IrqAffinityPolicy,
    ) -> anyhow::Result<Vec<ActionWarning>> {
        let snapshot = self.collect_snapshot(policy)?;
        let mut warnings = Vec::new();

        if snapshot.smp_affinity.trim() == self.smp_affinity.trim() {
            warnings.push(ActionWarning {
                message: format!(
                    "IRQ {} already has requested smp_affinity {}",
                    self.irq, self.smp_affinity
                ),
            });
        }

        Ok(warnings)
    }

    pub(super) fn dry_run_at(&self, policy: &IrqAffinityPolicy) -> anyhow::Result<ActionState> {
        let snapshot = self.collect_snapshot(policy)?;
        let pending_changes = usize::from(snapshot.smp_affinity.trim() != self.smp_affinity.trim());

        Ok(ActionState {
            applied: false,
            affected_tasks: pending_changes,
            checked_tasks: 1,
            pending_changes,
            warnings: Vec::new(),
        })
    }

    pub(super) fn verify_at(&self, policy: &IrqAffinityPolicy) -> anyhow::Result<ActionState> {
        let snapshot = self.collect_snapshot(policy)?;
        let pending_changes = usize::from(snapshot.smp_affinity.trim() != self.smp_affinity.trim());

        Ok(ActionState {
            applied: pending_changes == 0,
            affected_tasks: 1,
            checked_tasks: 1,
            pending_changes,
            warnings: Vec::new(),
        })
    }

    pub(super) fn collect_snapshot(
        &self,
        policy: &IrqAffinityPolicy,
    ) -> anyhow::Result<IrqAffinitySnapshot> {
        validate_policy_and_request(self, policy)?;
        validate_irq_identity(self)?;
        validate_affinity_value(&self.smp_affinity)?;

        let irq_dir = self.irq_dir();
        if !irq_dir.is_dir() {
            return Err(ActionBoundaryError::MissingPath {
                action_kind: "irq_affinity",
                path: irq_dir,
            }
            .into());
        }

        let smp_affinity_path = irq_dir.join("smp_affinity");
        ensure_writable_file(&smp_affinity_path)?;
        let current_affinity = read_trimmed(&smp_affinity_path)?;

        let current_device_hint = read_irq_device_hint(&irq_dir)
            .with_context(|| format!("failed to read stable device hint for IRQ {}", self.irq))?;

        if current_device_hint != self.device_hint {
            return Err(ActionBoundaryError::InvalidRequest {
                action_kind: "irq_affinity",
                reason: format!(
                    "IRQ {} device mapping changed: expected {:?}, actual {:?}",
                    self.irq, self.device_hint, current_device_hint
                ),
            }
            .into());
        }

        Ok(IrqAffinitySnapshot {
            irq: self.irq,
            device_hint: current_device_hint,
            smp_affinity: current_affinity,
        })
    }

    fn irq_dir(&self) -> PathBuf {
        self.irq_root.join(self.irq.to_string())
    }

    pub(super) fn smp_affinity_path(&self) -> PathBuf {
        self.irq_dir().join("smp_affinity")
    }
}

impl TuningAction for IrqAffinityAction {
    fn id(&self) -> ActionId {
        ActionId::new(format!(
            "irq-affinity:set:irq={}:affinity={}",
            self.irq, self.smp_affinity
        ))
    }

    fn describe(&self) -> String {
        format!(
            "set IRQ {} ({}) smp_affinity to {}",
            self.irq, self.device_hint, self.smp_affinity
        )
    }

    fn safety_class(&self) -> SafetyClass {
        match self.risk {
            IrqAffinityRisk::ReversibleMediumRisk => SafetyClass::ReversibleMediumRisk,
            IrqAffinityRisk::HighRisk => SafetyClass::HighRisk,
        }
    }

    fn preflight(&self) -> anyhow::Result<Vec<ActionWarning>> {
        self.preflight_with_policy(&IrqAffinityPolicy::default())
    }

    fn dry_run(&self) -> anyhow::Result<ActionState> {
        self.dry_run_at(&IrqAffinityPolicy::default())
    }

    fn apply(&self) -> crate::actions::ApplyResult {
        self.apply_with_policy(&IrqAffinityPolicy::default())
            .map_err(Into::into)
    }

    fn verify(&self) -> anyhow::Result<ActionState> {
        self.verify_at(&IrqAffinityPolicy::default())
    }

    fn rollback(&self, token: &RollbackToken) -> anyhow::Result<()> {
        let Some(records) = token.as_irq_affinity_restore() else {
            return Err(crate::actions::ActionError::invalid_rollback_token_kind(
                token.kind_error("irq-affinity-restore"),
            )
            .into());
        };

        let mut failures = Vec::new();

        for record in records {
            let irq_dir = self.irq_root.join(record.irq.to_string());
            if !irq_dir.is_dir() {
                failures.push(format!("IRQ {} directory disappeared", record.irq));
                continue;
            }

            match read_irq_device_hint(&irq_dir) {
                Ok(device_hint) if device_hint == record.device_hint => {}
                Ok(device_hint) => {
                    failures.push(format!(
                        "IRQ {} device mapping changed during rollback: expected {:?}, actual {:?}",
                        record.irq, record.device_hint, device_hint
                    ));
                    continue;
                }
                Err(err) => {
                    failures.push(format!(
                        "IRQ {} device mapping unreadable during rollback: {err:#}",
                        record.irq
                    ));
                    continue;
                }
            }

            let path = irq_dir.join("smp_affinity");
            if let Err(err) = write_trimmed(&path, &record.original_smp_affinity) {
                failures.push(format!(
                    "IRQ {} rollback write failed for {}: {err:#}",
                    record.irq,
                    path.display()
                ));
                continue;
            }

            match read_trimmed(&path) {
                Ok(actual)
                    if normalize_affinity(&actual)
                        == normalize_affinity(&record.original_smp_affinity) => {}
                Ok(actual) => failures.push(format!(
                    "IRQ {} rollback verification failed: requested={} actual={}",
                    record.irq, record.original_smp_affinity, actual
                )),
                Err(err) => failures.push(format!(
                    "IRQ {} rollback verification read failed: {err:#}",
                    record.irq
                )),
            }
        }

        if !failures.is_empty() {
            return Err(ActionBoundaryError::restore_failed(
                "irq_affinity",
                format!("failed to rollback IRQ affinity: {}", failures.join("; ")),
            )
            .into());
        }

        Ok(())
    }
}
