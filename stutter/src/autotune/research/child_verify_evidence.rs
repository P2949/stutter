use super::*;

/// The frames a receipt counted inside the attempt's native benchmark window. A receipt whose frame
/// buckets were truncated, or that has none, counts none: it cannot show how many were in the window.
///
/// The buckets are whole seconds while the window's ends are not, so the first and last second share frames from
/// outside the window and are left out: only seconds wholly inside count, never more than the window held. A malformed,
/// duplicated or unordered bucket list is not evidence at all and counts none; nothing is salvaged from it.
pub(super) fn frames_in_window(receipt: &serde_json::Value, process: &AttemptProcess) -> u64 {
    window_frames(receipt, process).unwrap_or(0)
}

/// Whether the receipts naming one attempt make its frames a measurement: exactly one receipt, eligible, about the very
/// process the sealed result names and holding the floor inside its window. The signal rows use the same rule.
pub fn receipt_eligible(mine: &[&serde_json::Value], process: Option<&AttemptProcess>) -> bool {
    let [only] = mine else {
        return false;
    };
    only["frame_verdict"] == "Eligible"
        && only["source_bound_to_game"] == true
        && process.is_some_and(|process| {
            only["pid"].as_u64() == Some(u64::from(process.pid.as_u32()))
                && only["start_ticks"].as_u64() == Some(process.start_ticks)
                && only["uid"].as_u64() == Some(u64::from(process.uid))
                && frames_in_window(only, process) >= super::super::quality::MIN_DIRECT_FRAMES
        })
}

/// The receipt's frames inside the process's own window; `None` when its buckets cannot show a count.
pub fn window_frames(receipt: &serde_json::Value, process: &AttemptProcess) -> Option<u64> {
    if receipt["frame_seconds_truncated"] != false {
        return None;
    }
    let buckets = receipt["frame_seconds"].as_array()?;
    let mut parsed = Vec::with_capacity(buckets.len());
    for bucket in buckets {
        let Some([second, count]) = bucket.as_array().map(Vec::as_slice) else {
            return None;
        };
        let (serde_json::Value::Number(second), serde_json::Value::Number(count)) = (second, count)
        else {
            return None;
        };
        let (Some(second), Some(count)) = (second.as_u64(), count.as_u64()) else {
            return None;
        };
        if parsed.last().is_some_and(|(last, _)| *last >= second) {
            return None;
        }
        parsed.push((second, count));
    }
    // An untruncated bucket list accounts for every frame the receipt counted: a total that disagrees is a receipt whose
    // population was altered or lost rows, and it is not evidence of how many frames the window held.
    let bucketed = parsed
        .iter()
        .try_fold(0u64, |total, (_, count)| total.checked_add(*count));
    if bucketed.is_none() || receipt["frames"].as_u64() != bucketed {
        return None;
    }
    let (first_whole, last_whole) = (
        process.started_unix.saturating_add(1),
        process.completed_unix.saturating_sub(1),
    );
    parsed
        .iter()
        .filter(|(second, _)| (first_whole..=last_whole).contains(second))
        .try_fold(0u64, |total, (_, count)| total.checked_add(*count))
}

/// The game process of every completed attempt, from its sealed record: a native completion's process, or a
/// long session's. A long attempt has no native result, so without this its action receipts could never be
/// attributed to an attempt.
pub fn processes_of(
    evidence: &std::collections::BTreeMap<u32, super::report::AttemptEvidenceV1>,
) -> Vec<AttemptProcess> {
    evidence
        .iter()
        .filter_map(|(slot, item)| {
            if let Some(native) = item.native_completion.as_ref() {
                let process = &native.process;
                return Some(AttemptProcess {
                    slot: *slot,
                    pid: process.pid,
                    start_ticks: process.start_ticks,
                    uid: process.uid,
                    started_unix: u64::try_from(native.started_unix_nanos / 1_000_000_000)
                        .unwrap_or(u64::MAX),
                    completed_unix: u64::try_from(native.completed_unix_nanos / 1_000_000_000)
                        .unwrap_or(u64::MAX),
                });
            }
            let session = item.long_session.as_ref()?;
            Some(AttemptProcess {
                slot: *slot,
                pid: session.process.pid,
                start_ticks: session.process.start_ticks,
                uid: session.process.uid,
                started_unix: session.started_unix,
                completed_unix: session.ended_unix,
            })
        })
        .collect()
}

/// The settlement of one child study from its own files.
pub fn settlement_of(
    studies: &File,
    name: &str,
    uid: u32,
    dispositions: &[super::child_ledger::Disposition],
    owner: u32,
    receipts: Option<&serde_json::Value>,
) -> super::action_coverage::Settlement {
    let restored = receipts.is_some_and(|receipts| {
        dispositions
            .iter()
            .find(|study| study.study_sha256.starts_with(name))
            .and_then(|study| study.stage.gated_action())
            .is_some_and(|action| receipts_valid(receipts, action, owner).is_ok())
    });
    let settled = super::action_coverage::settlement(
        study_file(studies, name, uid, super::action_coverage::MUTATION_LEDGER).as_ref(),
        receipts,
        restored,
        started_any(studies, name),
    );
    // A game acted on by an attempt that never completed must have its own receipt among the restored ones.
    let unsealed = study_file_state(studies, name, uid, super::driver_attempts::UNSEALED_FILE);
    if unsealed_covered(&unsealed, receipts) {
        settled
    } else {
        super::action_coverage::Settlement::Unknown
    }
}

/// Whether every process the unsealed provenance names has a receipt of its own. No such file: nothing to cover.
pub(super) fn unsealed_covered(unsealed: &FileState, receipts: Option<&serde_json::Value>) -> bool {
    let value = match unsealed {
        FileState::Absent => return true,
        FileState::Invalid => return false,
        FileState::Present(value) => value,
    };
    let held = receipts.and_then(serde_json::Value::as_array);
    // The worker's own account of each such game: its transactions prepared, applied and restored.
    let worker = value["worker"].as_array();
    value["processes"].as_array().is_some_and(|processes| {
        processes.iter().all(|process| {
            worker.is_some_and(|records| {
                process["pid"]
                    .as_u64()
                    .zip(process["start_ticks"].as_u64())
                    .is_some_and(|(pid, start_ticks)| {
                        super::worker_provenance::unsealed_restored(records, pid, start_ticks)
                            .is_ok()
                    })
            }) && held.is_some_and(|receipts| {
                receipts.iter().any(|receipt| {
                    receipt["pid"] == process["pid"]
                        && receipt["start_ticks"] == process["start_ticks"]
                })
            })
        })
    })
}

/// Whether the study's journal shows any attempt started; a journal that cannot be read counts as started.
fn started_any(studies: &File, name: &str) -> bool {
    let journal = crate::syscall::openat_dir_nofollow(studies.as_fd(), name)
        .map(File::from)
        .and_then(|dir| crate::syscall::openat_dir_nofollow(dir.as_fd(), "journal"));
    let Ok(journal) = journal else {
        return true;
    };
    std::fs::read_dir(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&journal)
    ))
    .map_or(true, |mut entries| entries.next().is_some())
}

impl super::child_verify::ChildrenVerification {
    /// Whether every study that could apply an action is shown to have left nothing behind, from its durable lifecycle:
    /// never started, no mutation, or applied and verified restored. An unknown one is unproven restoration, whatever its
    /// result. The campaign must also have an action study to speak of.
    pub fn actions_restored(&self, planned: &[super::child_ledger::Disposition]) -> bool {
        use super::{
            action_coverage::Settlement,
            child_study::{Stage, StudyResult},
        };
        let gated = |stage: &Stage| matches!(stage, Stage::Action(_) | Stage::PressureControl(_));
        planned
            .iter()
            .any(|study| matches!(study.stage, Stage::Action(_)))
            && planned
                .iter()
                .filter(|study| gated(&study.stage))
                .all(|study| {
                    let child = self
                        .children
                        .iter()
                        .find(|child| study.study_sha256.starts_with(&child.study));
                    let Some(child) = child else {
                        // No study directory: only a study decided without running can have none.
                        return matches!(
                            study.result,
                            Some(StudyResult::Blocked | StudyResult::DeferredBudget)
                        );
                    };
                    if study.result.is_none() {
                        return false;
                    }
                    match child.settlement {
                        // A qualified study stands on an applied and restored action.
                        Settlement::Settled => child.reconstruction,
                        Settlement::NoMutation | Settlement::NeverStarted => {
                            study.result != Some(StudyResult::Qualified)
                        }
                        Settlement::Unknown => false,
                    }
                })
    }
}

impl super::child_verify::ChildrenVerification {
    /// The study directories of the planned pressure controls that qualified and verified: the only records that can
    /// stand for the campaign's positive control.
    pub fn qualified_controls(&self, planned: &[super::child_ledger::Disposition]) -> Vec<String> {
        use super::child_study::{Stage, StudyResult};
        planned
            .iter()
            .filter(|study| {
                matches!(study.stage, Stage::PressureControl(_))
                    && study.result == Some(StudyResult::Qualified)
            })
            .filter_map(|study| {
                self.children.iter().find(|child| {
                    study.study_sha256.starts_with(&child.study)
                        && child.reconstruction
                        && child.raw_files_verified
                        && child.problem.is_none()
                })
            })
            .map(|child| child.study.clone())
            .collect()
    }
}

#[cfg(test)]
mod frame_window_tests {
    use serde_json::json;

    use super::*;

    fn process(started_unix: u64, completed_unix: u64) -> AttemptProcess {
        AttemptProcess {
            slot: 0,
            pid: stutter_core::ids::Pid::new(1),
            start_ticks: 1,
            uid: 1000,
            started_unix,
            completed_unix,
        }
    }

    fn receipt(buckets: serde_json::Value) -> serde_json::Value {
        let frames: u64 = buckets.as_array().map_or(0, |all| {
            all.iter()
                .filter_map(|b| b[1].as_u64())
                .fold(0u64, u64::saturating_add)
        });
        json!({ "frames": frames, "frame_seconds_truncated": false, "frame_seconds": buckets })
    }

    #[test]
    fn the_seconds_that_share_the_window_boundary_are_left_out() {
        let window = process(100, 104);
        // 100 and 104 straddle the window's ends; only 101..=103 are wholly inside.
        let counted = frames_in_window(
            &receipt(json!([
                [99, 7],
                [100, 5],
                [101, 10],
                [102, 10],
                [103, 10],
                [104, 5],
                [105, 7]
            ])),
            &window,
        );
        assert_eq!(counted, 30);
        assert_eq!(
            frames_in_window(&receipt(json!([[100, 5]])), &process(100, 100)),
            0
        );
    }

    #[test]
    fn malformed_duplicate_or_unordered_buckets_count_nothing() {
        let window = process(100, 110);
        for bad in [
            json!([[101, 10], [101, 10]]),
            json!([[103, 10], [102, 10]]),
            json!([[101, 10], "x"]),
            json!([[101, 10], [102]]),
            json!([[101, 10], [102, -1]]),
            json!([[101, 10], [102, 1.5]]),
            json!([[101, 10], [102, 3, 4]]),
            json!([[101, u64::MAX], [102, 1]]),
        ] {
            assert_eq!(frames_in_window(&receipt(bad.clone()), &window), 0, "{bad}");
        }
        assert_eq!(
            frames_in_window(
                &json!({ "frame_seconds_truncated": true, "frame_seconds": [[101, 5]] }),
                &window
            ),
            0
        );
        assert_eq!(
            frames_in_window(&json!({ "frame_seconds_truncated": false }), &window),
            0
        );
        // A total the buckets do not add up to (rows lost or invented) counts nothing, either way.
        for frames in [29, 31] {
            let mut skewed = receipt(json!([[101, 10], [102, 10], [103, 10]]));
            skewed["frames"] = json!(frames);
            assert_eq!(frames_in_window(&skewed, &window), 0, "{frames}");
        }
    }
}
