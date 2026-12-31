//! For each reason a study or gate did not pass: the plan's own failure name where it has one (PLAN 7.1) and the
//! exact condition that would unblock it (PLAN 10). A reason not listed is stated as such, never given a guess.

#[path = "final_bundle_codes.rs"]
mod codes;
use codes::CODES;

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
