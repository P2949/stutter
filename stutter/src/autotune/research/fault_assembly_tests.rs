//! Tests of the fault matrix assembly: the binding of every benign case to its campaign, attempt and launch request.

#[cfg(test)]
mod binding_tests {
    use std::{fs::File, os::unix::fs::PermissionsExt};

    use super::super::*;

    #[test]
    fn a_failed_fault_record_cannot_be_hidden_by_an_earlier_pass() {
        let root = tempfile::tempdir().unwrap();
        let class = "worker_death_tokens_settled";
        let binary = "a".repeat(64);
        for (name, outcome) in [("a-pass.json", "passed"), ("z-failure.json", "failed")] {
            std::fs::write(
                root.path().join(name),
                serde_json::to_vec(&json!({
                    "class": class,
                    "mode": "fixture",
                    "outcome": outcome,
                    "binary_sha256": binary,
                }))
                .unwrap(),
            )
            .unwrap();
        }

        let files = files_in(root.path());
        assert!(passing(&files, class, &binary, None).is_none());
    }

    fn private_file(path: &Path, bytes: &[u8]) {
        std::fs::write(path, bytes).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn a_cancel_record_must_reopen_its_exact_child_intent_schedule_and_launch_request() {
        use crate::autotune::research::{
            AttemptOutcome, AttemptRecord, ProtonSource, ResearchJournal,
        };

        let root = tempfile::tempdir().unwrap();
        let mut intent = crate::autotune::research::tests::intent();
        intent.uid = crate::syscall::geteuid();
        intent.boot_id = crate::telemetry::identity::read_boot_id().unwrap();
        intent.child_study_sha256 = Some("a".repeat(64));
        intent.tools.push(crate::autotune::research::ResearchTool {
            source: ProtonSource::ValveStable,
            identity_sha256: "9".repeat(64),
        });
        let schedule = crate::autotune::research::driver::build_schedule(&intent).unwrap();
        let study_path = root
            .path()
            .join(&intent.child_study_sha256.as_ref().unwrap()[..16]);
        std::fs::create_dir(&study_path).unwrap();
        std::fs::set_permissions(&study_path, std::fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["journal", "dispatch"] {
            std::fs::create_dir(study_path.join(name)).unwrap();
            std::fs::set_permissions(
                study_path.join(name),
                std::fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        let intent_bytes = serde_json::to_vec(&intent).unwrap();
        private_file(&study_path.join("intent.json"), &intent_bytes);
        let journal_dir =
            crate::syscall::open_dir_no_symlinks(&study_path.join("journal")).unwrap();
        let mut journal = ResearchJournal::open(journal_dir, intent.uid, schedule.clone()).unwrap();
        let slot = journal.start().unwrap();
        let dispatch =
            File::from(crate::syscall::open_dir_no_symlinks(&study_path.join("dispatch")).unwrap());
        let attempt_name = slot.dir_name();
        crate::syscall::mkdir_private_at(dispatch.as_fd(), &attempt_name).unwrap();
        let attempt = File::from(
            crate::syscall::openat_dir_nofollow(dispatch.as_fd(), &attempt_name).unwrap(),
        );
        crate::autotune::research::dispatch_context::mark_launch_requested(&attempt).unwrap();
        let marker = crate::autotune::research::report_store::read_private(
            &attempt,
            "launch-requested",
            intent.uid,
        )
        .unwrap();
        journal
            .seal(AttemptRecord {
                slot: slot.clone(),
                outcome: AttemptOutcome::Failed {
                    code: "Cancelled".into(),
                },
            })
            .unwrap();
        drop(journal);
        let tool = intent
            .tools
            .iter()
            .find(|tool| tool.source == slot.arm)
            .unwrap();
        let planned = serde_json::json!({
            "case_id": "launch_cancellation_bounded",
            "study_sha256": intent.digest().unwrap(),
            "funnel_study_sha256": intent.child_study_sha256,
            "context_sha256": slot.context_sha256,
            "slot_index": slot.index,
            "try": slot.attempt,
            "arm": slot.arm,
            "build_id": intent.build_id,
            "tool_identity_sha256": tool.identity_sha256,
            "intent_sha256": stutter_core::hash::sha256_hex(&intent_bytes),
            "boot_id": intent.boot_id,
            "source_sha256": intent.source_sha256,
            "policy_sha256": intent.policy_sha256
        });
        let detail = serde_json::json!({
            "planned": planned,
            "launch_request_sha256": stutter_core::hash::sha256_hex(&marker)
        });
        let probe = study_path.join("fault-probe-launch-cancellation.json");
        assert_eq!(detail["planned"]["study_sha256"], intent.digest().unwrap());
        assert_eq!(
            detail["planned"]["funnel_study_sha256"],
            intent.child_study_sha256.as_deref().unwrap()
        );
        assert_eq!(detail["planned"]["context_sha256"], slot.context_sha256);
        assert_eq!(
            detail["planned"]["tool_identity_sha256"],
            tool.identity_sha256
        );
        assert!(launch_binding_matches(
            &probe,
            "launch_cancellation_bounded",
            &detail
        ));
        let mut changed = detail.clone();
        changed["planned"]["tool_identity_sha256"] = serde_json::json!("0".repeat(64));
        assert!(!launch_binding_matches(
            &probe,
            "launch_cancellation_bounded",
            &changed
        ));
        // The same attempt, request and plan presented as a different fault: the journal sealed it as a cancellation, so the outcome
        // it holds is not a desktop interruption or a completed attempt a worker refused a request in.
        for class in [
            "focus_interruption_cancels_and_restores",
            "worker_denial_restores_without_write",
        ] {
            let mut other = detail.clone();
            other["planned"]["case_id"] = serde_json::json!(class);
            assert!(
                !launch_binding_matches(&probe, class, &other),
                "{class} must not stand on a cancelled try"
            );
        }
        changed = detail;
        changed["launch_request_sha256"] = serde_json::json!("0".repeat(64));
        assert!(!launch_binding_matches(
            &probe,
            "launch_cancellation_bounded",
            &changed
        ));
    }

    #[test]
    fn an_unresolved_record_must_reopen_the_exact_unsealed_started_attempt() {
        use crate::autotune::research::{ProtonSource, ResearchJournal};

        let root = tempfile::tempdir().unwrap();
        let mut intent = crate::autotune::research::tests::intent();
        intent.uid = crate::syscall::geteuid();
        intent.boot_id = crate::telemetry::identity::read_boot_id().unwrap();
        intent.child_study_sha256 = Some("b".repeat(64));
        intent.tools.push(crate::autotune::research::ResearchTool {
            source: ProtonSource::ValveStable,
            identity_sha256: "8".repeat(64),
        });
        let schedule = crate::autotune::research::driver::build_schedule(&intent).unwrap();
        let slot = schedule[0].clone();
        let study_path = root
            .path()
            .join(&intent.child_study_sha256.as_ref().unwrap()[..16]);
        std::fs::create_dir(&study_path).unwrap();
        std::fs::set_permissions(&study_path, std::fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["journal", "dispatch"] {
            std::fs::create_dir(study_path.join(name)).unwrap();
            std::fs::set_permissions(
                study_path.join(name),
                std::fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        let intent_bytes = serde_json::to_vec(&intent).unwrap();
        private_file(&study_path.join("intent.json"), &intent_bytes);
        let journal_dir =
            crate::syscall::open_dir_no_symlinks(&study_path.join("journal")).unwrap();
        let mut journal = ResearchJournal::open(journal_dir, intent.uid, schedule).unwrap();
        assert_eq!(journal.start().unwrap(), slot);
        drop(journal); // A durable start with no seal is the unresolved ownership evidence.

        let dispatch =
            File::from(crate::syscall::open_dir_no_symlinks(&study_path.join("dispatch")).unwrap());
        let attempt_name = slot.dir_name();
        crate::syscall::mkdir_private_at(dispatch.as_fd(), &attempt_name).unwrap();
        let attempt = File::from(
            crate::syscall::openat_dir_nofollow(dispatch.as_fd(), &attempt_name).unwrap(),
        );
        crate::autotune::research::dispatch_context::mark_launch_requested(&attempt).unwrap();
        let marker = crate::autotune::research::report_store::read_private(
            &attempt,
            "launch-requested",
            intent.uid,
        )
        .unwrap();
        let tool = intent
            .tools
            .iter()
            .find(|tool| tool.source == slot.arm)
            .unwrap();
        let detail = serde_json::json!({
            "planned": {
                "case_id": "unresolved_launch_retains_ownership",
                "study_sha256": intent.digest().unwrap(),
                "funnel_study_sha256": intent.child_study_sha256,
                "context_sha256": slot.context_sha256,
                "slot_index": slot.index,
                "try": slot.attempt,
                "arm": slot.arm,
                "build_id": intent.build_id,
                "tool_identity_sha256": tool.identity_sha256,
                "intent_sha256": stutter_core::hash::sha256_hex(&intent_bytes),
                "boot_id": intent.boot_id,
                "source_sha256": intent.source_sha256,
                "policy_sha256": intent.policy_sha256
            },
            "launch_request_sha256": stutter_core::hash::sha256_hex(&marker),
            "journal_sealed_before": 0
        });
        let probe = study_path.join("fault-probe-unresolved-launch.json");
        assert!(launch_binding_matches(
            &probe,
            "unresolved_launch_retains_ownership",
            &detail
        ));
        // A refusal that claims another journal boundary, or none, was not observed while this try was the open one.
        let mut moved = detail.clone();
        moved["journal_sealed_before"] = serde_json::json!(1);
        assert!(!launch_binding_matches(
            &probe,
            "unresolved_launch_retains_ownership",
            &moved
        ));
        let mut unbounded = detail.clone();
        unbounded
            .as_object_mut()
            .unwrap()
            .remove("journal_sealed_before");
        assert!(!launch_binding_matches(
            &probe,
            "unresolved_launch_retains_ownership",
            &unbounded
        ));
        let detail_again = detail.clone();
        let mut changed = detail;
        changed["planned"]["slot_index"] = serde_json::json!(slot.index + 1);
        assert!(!launch_binding_matches(
            &probe,
            "unresolved_launch_retains_ownership",
            &changed
        ));
        // The same refusal, read after the try was independently settled and sealed, is still that try's own evidence; a record for
        // a try that never existed is not.
        let schedule = crate::autotune::research::driver::build_schedule(&intent).unwrap();
        let (mut journal, active) = ResearchJournal::open_for_recovery(
            crate::syscall::open_dir_no_symlinks(&study_path.join("journal")).unwrap(),
            intent.uid,
            schedule,
        )
        .unwrap();
        assert_eq!(active, Some(slot.clone()));
        journal
            .seal(crate::autotune::research::AttemptRecord {
                slot: slot.clone(),
                outcome: crate::autotune::research::AttemptOutcome::Failed {
                    code: "Cancelled".into(),
                },
            })
            .unwrap();
        drop(journal);
        assert!(launch_binding_matches(
            &probe,
            "unresolved_launch_retains_ownership",
            &detail_again
        ));
        assert!(!launch_binding_matches(
            &probe,
            "unresolved_launch_retains_ownership",
            &changed
        ));
        // Its settlement must be the one seal added after the boundary: a refusal claiming a later boundary is not this try's.
        assert!(!launch_binding_matches(
            &probe,
            "unresolved_launch_retains_ownership",
            &moved
        ));
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::super::*;

    fn private_intent(campaign: &Path, intent: &crate::autotune::research::ResearchIntentV1) {
        let path = campaign.join("intent.json");
        std::fs::write(&path, serde_json::to_vec(intent).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn put(dir: &Path, name: &str, record: &Value) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), serde_json::to_vec(record).unwrap()).unwrap();
    }

    #[test]
    fn a_matrix_is_written_only_from_a_passing_record_of_every_class() {
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut intent = crate::autotune::research::tests::intent();
        intent.uid = crate::syscall::geteuid();
        let campaign = root.path().join(&intent.digest().unwrap()[..16]);
        let study = campaign.join("studies/one");
        let binary = "ab".repeat(32);
        std::fs::create_dir_all(&study).unwrap();
        std::fs::set_permissions(&campaign, std::fs::Permissions::from_mode(0o700)).unwrap();
        private_intent(&campaign, &intent);
        let now = u64::try_from(crate::audit::unix_nanos_now() / 1_000_000_000).unwrap() + 5;
        for (index, class) in REQUIRED_CLASSES.iter().enumerate() {
            let fixture = DESTRUCTIVE_CLASSES.contains(class);
            let record = json!({ "class": class, "mode": if fixture { "fixture" } else { "physical" },
                "outcome": "passed", "binary_sha256": binary, "detail": semantics::passing_detail(class) });
            let (dir, name) = if fixture {
                (root.path().join(EVIDENCE_DIR), format!("f{index}.json"))
            } else {
                (study.clone(), format!("{PROBE_PREFIX}{index}.json"))
            };
            put(&dir, &name, &record);
        }
        // The worker's own history beside the probes: it applied once, on the game, and never touched the bystander.
        let history = |process: (u32, u64)| {
            let mut export = crate::autotune::research::evidence_producers::WorkerExport::default();
            export.transaction(
                "tx",
                "cpu-affinity-profile:g",
                process,
                (1_100, 1_101, 1_104),
            );
            serde_json::to_vec(export.records()).unwrap()
        };
        let archive = study.join(crate::autotune::research::worker_provenance::FILE);
        // Without the history the bystander record cannot be cross-checked, so there is no matrix.
        let missing = assemble_from_campaign(root.path(), &campaign, &binary, now).unwrap();
        assert!(!missing);
        // A history in which the worker issued a transaction for the bystander contradicts the record.
        std::fs::write(&archive, history((7, 70))).unwrap();
        assert!(!assemble_from_campaign(root.path(), &campaign, &binary, now + 2).unwrap());
        std::fs::write(&archive, history((100, 50))).unwrap();
        // Fabricated physical G6 records without child intent, schedule, journal and launch request
        // must not complete the matrix even when every JSON field claims PASS.
        assert!(!assemble_from_campaign(root.path(), &campaign, &binary, now + 4).unwrap());
        assert!(
            crate::autotune::research::fault_matrix::gate_status(
                crate::autotune::research::fault_matrix::Roots {
                    receipt: root.path(),
                    original: root.path()
                },
                &binary,
                now + 4,
                &intent
            )
            .is_err()
        );
        // Another binary's records count for nothing.
        let other = tempfile::tempdir().unwrap();
        std::fs::set_permissions(other.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        // Assembling the same campaign again from a root that holds different evidence, or for another binary, disagrees with the
        // obligation outcomes the first assembly settled: that is a refusal, never a rewrite and never a matrix.
        for (target, other_binary, at) in [
            (other.path(), binary.clone(), now),
            (root.path(), "cd".repeat(32), now + 1),
        ] {
            let error = assemble_from_campaign(target, &campaign, &other_binary, at)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("ObligationOutcomesConflictWithTheFirstSettlement"),
                "{error}"
            );
        }
        assert!(
            !other
                .path()
                .join(format!("{NOTE_PREFIX}{now}.json"))
                .exists()
        );
    }
}

#[cfg(test)]
mod attempt_binding_tests {
    use std::os::unix::fs::PermissionsExt;

    use super::super::*;

    /// A study directory under `root` holding `child` as its intent, named as the funnel names it, with a probe file in it.
    fn study_with(
        root: &Path,
        child: &crate::autotune::research::ResearchIntentV1,
    ) -> std::path::PathBuf {
        let name = &child.child_study_sha256.as_ref().unwrap()[..16];
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let intent = dir.join("intent.json");
        std::fs::write(&intent, serde_json::to_vec(child).unwrap()).unwrap();
        std::fs::set_permissions(&intent, std::fs::Permissions::from_mode(0o600)).unwrap();
        dir.join("fault-probe-wrong-target.json")
    }

    #[test]
    fn a_probe_belongs_to_the_campaign_only_through_a_study_that_campaign_planned() {
        let mut parent = crate::autotune::research::tests::intent();
        parent.uid = crate::syscall::geteuid();
        parent.tools.push(crate::autotune::research::ResearchTool {
            source: crate::autotune::research::ProtonSource::ValveStable,
            identity_sha256: "8".repeat(64),
        });
        let planned = crate::autotune::research::child_study::plan(&parent).unwrap();
        let study = planned.first().expect("the plan names studies");
        let mut child = parent.clone();
        child.child_study_sha256 = Some(study.study_sha256.clone());
        let root = tempfile::tempdir().unwrap();
        let probe = study_with(root.path(), &child);
        let detail = json!({ "planned": {
            "funnel_study_sha256": study.study_sha256, "slot_index": 2, "try": 1 },
            "launch_request_sha256": "e".repeat(64) });
        let reference = attempt_ref(&probe, &detail, &parent).expect("this campaign's own study");
        assert_eq!(reference.funnel_study_sha256, study.study_sha256);
        assert_eq!(
            (reference.slot_index, reference.attempt),
            (Some(2), Some(1))
        );
        // A record whose own `planned` names another study is not about this one.
        let mut elsewhere = detail.clone();
        elsewhere["planned"]["funnel_study_sha256"] = json!("f".repeat(64));
        assert!(attempt_ref(&probe, &elsewhere, &parent).is_none());
        // A study of another boot, build or window is another campaign's, even for the same binary.
        type Edit = fn(&mut crate::autotune::research::ResearchIntentV1);
        let edits: [Edit; 4] = [
            |c| c.boot_id = "00000000-0000-0000-0000-0000000000ff".into(),
            |c| c.build_id += 1,
            |c| c.deadline_unix_seconds += 1,
            |c| c.source_sha256 = "d".repeat(64),
        ];
        for edit in edits {
            let mut foreign = child.clone();
            edit(&mut foreign);
            let other = tempfile::tempdir().unwrap();
            let probe = study_with(other.path(), &foreign);
            assert!(attempt_ref(&probe, &detail, &parent).is_none());
        }
        // And one the campaign never planned, however well it matches otherwise.
        let mut unplanned = child.clone();
        unplanned.child_study_sha256 = Some("c".repeat(64));
        let other = tempfile::tempdir().unwrap();
        let probe = study_with(other.path(), &unplanned);
        assert!(attempt_ref(&probe, &detail, &parent).is_none());
    }
}
